//! One client connection: handshake, then a request loop, with a second
//! thread writing the outbox.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use sshr_proto::local_ipc::LocalStream;
use sshr_proto::term::{ErrorCode, TermHelloAck};
use sshr_proto::{write_magic_for, FrameReader, ProtoError, TermMessage, TERM_PROTO_VERSION};

use super::daemon::{Daemon, NewSession};
use super::outbox::Outbox;
use super::takeover::{self, TakeOver};
use super::{now_secs, Refusal};

/// Clients ping every few seconds. One that stays silent this long is gone,
/// even if sshd has not noticed yet.
const SILENCE_LIMIT_SECS: u64 = 60;

pub struct Connection {
    pub id: u64,
    pub outbox: Arc<Outbox>,
    socket: LocalStream,
    /// Set after the handshake; only then announcements are sent.
    ready: AtomicBool,
    last_seen: AtomicU64,
}

impl Connection {
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    pub fn close_if_silent(&self) {
        if now_secs().saturating_sub(self.last_seen.load(Ordering::Relaxed)) > SILENCE_LIMIT_SECS {
            tracing::info!(connection = self.id, "client silent, closing");
            let _ = self.socket.shutdown();
        }
    }
}

pub fn spawn(id: u64, stream: LocalStream, daemon: Arc<Daemon>) -> io::Result<()> {
    let connection = Arc::new(Connection {
        id,
        outbox: Arc::default(),
        socket: stream.try_clone()?,
        ready: AtomicBool::new(false),
        last_seen: AtomicU64::new(now_secs()),
    });
    let writer = stream.try_clone()?;
    let write = thread::Builder::new().name(format!("term-out-{id}")).spawn({
        let (connection, daemon) = (connection.clone(), daemon.clone());
        move || write_loop(&connection, writer, &daemon)
    })?;
    thread::Builder::new().name(format!("term-in-{id}")).spawn(move || {
        daemon.add_connection(connection.clone());
        match serve(&connection, stream, &daemon) {
            Ok(()) => tracing::info!(connection = id, "client disconnected"),
            Err(e) => tracing::warn!(connection = id, error = %e, "connection failed"),
        }
        daemon.remove_connection(id);
        connection.outbox.close();
        let _ = write.join();
        let _ = connection.socket.shutdown();
    })?;
    Ok(())
}

fn write_loop(connection: &Connection, mut stream: LocalStream, daemon: &Daemon) {
    let resync = |id| {
        if let Ok(session) = daemon.session(id) {
            session.resync(connection.id);
        }
    };
    let result = write_magic_for::<TermMessage, _>(&mut stream)
        .map_err(ProtoError::from)
        .and_then(|()| connection.outbox.write_to(&mut stream, resync));
    if let Err(e) = result {
        tracing::debug!(connection = connection.id, error = %e, "writing to client ended");
        connection.outbox.close();
        // Ends the request loop too.
        let _ = connection.socket.shutdown();
    }
}

fn serve(connection: &Connection, stream: LocalStream, daemon: &Arc<Daemon>) -> Result<(), ProtoError> {
    let mut reader = FrameReader::<_, TermMessage>::for_messages(stream).with_version_probe();
    let Some(first) = reader.read_message()? else { return Ok(()) };
    if !handshake(connection, first, daemon) {
        return Ok(());
    }
    while let Some(msg) = reader.read_message()? {
        connection.last_seen.store(now_secs(), Ordering::Relaxed);
        if let Err(refusal) = handle(connection, msg, daemon) {
            tracing::info!(connection = connection.id, code = ?refusal.code, message = refusal.message, "request refused");
            connection.outbox.push(refusal.into_message());
        }
    }
    Ok(())
}

fn handshake(connection: &Connection, first: TermMessage, daemon: &Daemon) -> bool {
    let TermMessage::Hello(hello) = first else {
        connection.outbox.push(Refusal::new(ErrorCode::InvalidRequest, "第一条消息必须是 Hello").into_message());
        return false;
    };
    tracing::info!(connection = connection.id, version = hello.proto_version, client = hello.client_name, kind = ?hello.client_kind, "client hello");
    if hello.proto_version != TERM_PROTO_VERSION {
        let host = env!("CARGO_PKG_VERSION");
        let message = format!("会话协议版本不一致（被控端 {host}），请把两端升级到同一版本");
        connection.outbox.push(Refusal::new(ErrorCode::VersionMismatch, message).into_message());
        return false;
    }
    connection.outbox.push(TermMessage::HelloAck(TermHelloAck {
        proto_version: TERM_PROTO_VERSION,
        host_version: TermHelloAck::tagged_version(env!("CARGO_PKG_VERSION")),
        home_dir: daemon.home().to_string_lossy().into_owned(),
        user: std::env::var("USER").unwrap_or_default(),
    }));
    connection.ready.store(true, Ordering::SeqCst);
    true
}

fn handle(connection: &Connection, msg: TermMessage, daemon: &Arc<Daemon>) -> Result<(), Refusal> {
    let outbox = &connection.outbox;
    match msg {
        TermMessage::ListSessions => daemon.send_list(outbox),
        TermMessage::ListHistory => outbox.push(TermMessage::History(daemon.list_history())),
        TermMessage::ListDirs { path } => {
            tracing::info!(connection = connection.id, path, "list directories");
            outbox.push(daemon.list_dirs(path)?);
        }
        TermMessage::Create { kind, cwd, resume, cols, rows } => {
            tracing::info!(connection = connection.id, ?kind, cwd, resume, cols, rows, "create session");
            let session = daemon.create(NewSession { kind, cwd, resume, cols, rows }, outbox)?;
            outbox.push(TermMessage::Created(session.info()));
            session.attach(connection.id, outbox, cols, rows)?;
        }
        TermMessage::Restart { id } => {
            tracing::info!(connection = connection.id, id, "restart session");
            let session = daemon.restart(id, outbox)?;
            let info = session.info();
            let (cols, rows) = (info.cols, info.rows);
            outbox.push(TermMessage::Created(info));
            session.attach(connection.id, outbox, cols, rows)?;
        }
        TermMessage::Attach { id, cols, rows } => {
            tracing::info!(connection = connection.id, id, cols, rows, "attach");
            let session = daemon.session(id)?;
            if session.attach(connection.id, outbox, cols, rows)? {
                daemon.announce_size(&session);
            }
        }
        TermMessage::Detach { id } => {
            tracing::info!(connection = connection.id, id, "detach");
            daemon.session(id)?.detach(connection.id);
        }
        TermMessage::Input { id, data } => {
            let session = daemon.session(id)?;
            if session.input(connection.id, data)? {
                daemon.announce_size(&session);
            }
        }
        TermMessage::Resize { id, cols, rows } => {
            tracing::debug!(connection = connection.id, id, cols, rows, "resize");
            let session = daemon.session(id)?;
            if session.set_size(connection.id, cols, rows) {
                daemon.announce_size(&session);
            }
        }
        TermMessage::Close { id } => {
            tracing::info!(connection = connection.id, id, "close session");
            daemon.close(id)?;
        }
        TermMessage::WatchExternal => {
            tracing::info!(connection = connection.id, "watch sessions elsewhere");
            daemon.watch().watch_list(daemon, connection.id, outbox)?;
        }
        TermMessage::OpenProgress { process } => {
            tracing::info!(connection = connection.id, ?process, "open progress");
            daemon.watch().open_progress(daemon, connection.id, outbox, process)?;
        }
        TermMessage::CloseProgress => {
            tracing::info!(connection = connection.id, "close progress");
            daemon.watch().close_progress(connection.id);
        }
        TermMessage::TakeOver { claude_session_id, process, cols, rows } => {
            tracing::info!(connection = connection.id, claude_session_id, ?process, cols, rows, "take session over");
            takeover::start(daemon, TakeOver { claude_session_id, process, cols, rows }, connection.id, outbox);
        }
        TermMessage::Ping { seq } => outbox.push(TermMessage::Pong { seq }),
        other => {
            tracing::warn!(connection = connection.id, "unexpected message {other:?}");
            return Err(Refusal::new(ErrorCode::InvalidRequest, "被控端不接受这种消息"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use sshr_proto::local_ipc::LocalListener;
    use sshr_proto::term::{SessionInfo, SessionState};

    use super::super::outbox::Next;
    use super::super::store::tests::session;
    use super::super::store::{Saved, Store};
    use super::*;

    fn finished(id: u64) -> SessionInfo {
        session(id, SessionState::Exited { code: 0 })
    }

    /// A daemon with sessions `1..=count` and one client past its handshake.
    fn daemon_with_client(count: u64) -> (tempfile::TempDir, Arc<Daemon>, Arc<Connection>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("sessions.json"));
        store.save(&Saved { next_id: count + 1, sessions: (1..=count).map(finished).collect() }).unwrap();
        let daemon = Daemon::new(dir.path().into(), store);
        let listener = LocalListener::bind_private("term-test").unwrap();
        let connection = Arc::new(Connection {
            id: 1,
            outbox: Arc::default(),
            socket: LocalStream::connect(listener.endpoint()).unwrap(),
            ready: AtomicBool::new(true),
            last_seen: AtomicU64::new(now_secs()),
        });
        daemon.add_connection(connection.clone());
        (dir, daemon, connection)
    }

    /// Everything queued for the client; nothing can be queued afterwards.
    fn sent(connection: &Connection) -> Vec<TermMessage> {
        connection.outbox.close();
        let next = || match connection.outbox.next(Instant::now()) {
            Next::Send(msg) => Some(msg),
            _ => None,
        };
        std::iter::from_fn(next).collect()
    }

    #[test]
    fn a_list_never_contains_a_session_already_reported_as_removed() {
        const SESSIONS: u64 = 300;
        let (_dir, daemon, connection) = daemon_with_client(SESSIONS);
        let closing = AtomicBool::new(true);
        thread::scope(|scope| {
            scope.spawn(|| {
                while closing.load(Ordering::SeqCst) {
                    handle(&connection, TermMessage::ListSessions, &daemon).unwrap();
                }
            });
            let closed: Result<Vec<_>, _> = (1..=SESSIONS).map(|id| daemon.close(id)).collect();
            // Before the check, or a failure would leave the other thread running.
            closing.store(false, Ordering::SeqCst);
            closed.unwrap();
        });

        let mut removed = 0;
        for msg in sent(&connection) {
            match msg {
                TermMessage::Removed { id } => removed = id,
                TermMessage::Sessions(list) => {
                    let first = list.first().map(|info| info.id);
                    assert!(first.is_none_or(|id| id > removed), "session {first:?} listed after {removed} was removed");
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(removed, SESSIONS);
    }

    #[test]
    fn a_removed_session_is_not_announced_again() {
        let (_dir, daemon, connection) = daemon_with_client(1);
        let session = daemon.session(1).unwrap();
        daemon.announce_size(&session);
        daemon.close(1).unwrap();
        // A resize that was being handled while the session was closed.
        daemon.announce_size(&session);
        assert_eq!(sent(&connection), [TermMessage::SessionChanged(finished(1)), TermMessage::Removed { id: 1 }]);
    }
}
