//! One client session: magic, handshake, then the message loop until the peer
//! leaves, goes idle, or the server replaces the session.

use std::cell::Cell;
use std::io::{Read, Write};
use std::time::Duration;

use anyhow::Result;
use sshr_proto::crossbeam_channel::{select, Receiver};
use sshr_proto::local_ipc::LocalStream;
use sshr_proto::{
    write_magic, Connection, FrameReader, Hello, HelloAck, Message, Os, ShutdownWrite, IDLE_TIMEOUT, PROTO_VERSION,
};

use crate::media::Media;
use crate::platform::Platform;

/// How long teardown waits for the reader/writer threads at each step.
const JOIN_GRACE: Duration = Duration::from_secs(2);

/// Byte stream for one session.
pub struct Transport<R, W> {
    pub reader: R,
    pub writer: W,
    /// For local-channel sessions: a clone of the connection, shut down during
    /// teardown so a blocked reader thread returns. `None` for stdio.
    pub socket: Option<LocalStream>,
}

/// Why a session ended; decides what (if anything) is sent to the peer last.
#[derive(Debug, Clone, PartialEq)]
pub enum End {
    PeerClosed,
    PeerBye(String),
    PeerError(String),
    IdleTimeout,
    /// Stopped by the server, e.g. replaced by a newer session.
    Stopped(String),
    /// Protocol violation on our side's terms (version mismatch, bad display, ...).
    Fatal(String),
}

impl End {
    fn farewell(&self) -> Option<Message> {
        match self {
            End::Stopped(reason) => Some(Message::Bye { message: reason.clone() }),
            End::IdleTimeout => Some(Message::Bye { message: "idle timeout".into() }),
            End::Fatal(message) => Some(Message::Error { message: message.clone() }),
            End::PeerClosed | End::PeerBye(_) | End::PeerError(_) => None,
        }
    }
}

/// Runs a session to completion. `stop` delivers a reason when the server wants
/// it gone. `on_hello` runs once a valid `Hello` arrives, before any media starts.
pub fn run_session<R, W>(
    id: u64,
    transport: Transport<R, W>,
    platform: &dyn Platform,
    stop: Receiver<String>,
    on_hello: impl FnOnce(),
) -> Result<End>
where
    R: Read + Send + 'static,
    W: Write + ShutdownWrite + Send + 'static,
{
    let span = tracing::info_span!("session", id);
    let _guard = span.enter();
    // Connections that leave before Hello are mostly probes checking whether
    // the service runs; they only show up in debug logs.
    tracing::debug!("connection accepted");
    let Transport { reader, mut writer, socket } = transport;
    if let Err(e) = write_magic(&mut writer) {
        tracing::debug!(error = %e, "peer gone before the stream header");
        return Ok(End::PeerClosed);
    }
    let conn = Connection::spawn(FrameReader::new(reader).with_version_probe(), writer);
    let greeted = Cell::new(false);
    let end = drive(&conn, platform, &stop, || {
        greeted.set(true);
        on_hello();
    });
    if greeted.get() || end != End::PeerClosed {
        tracing::info!(reason = ?end, "session ended");
    } else {
        tracing::debug!("connection closed before Hello");
    }
    close_queue(&conn, &end);
    shutdown(conn, socket.as_ref());
    Ok(end)
}

/// Queues the farewell for `end` (if any) and closes the send queue. Idempotent.
fn close_queue(conn: &Connection, end: &End) {
    if conn.queue.is_closed() {
        return;
    }
    if let Some(msg) = end.farewell() {
        let _ = conn.queue.send(msg);
    }
    conn.queue.close();
}

fn drive(conn: &Connection, platform: &dyn Platform, stop: &Receiver<String>, on_hello: impl FnOnce()) -> End {
    let hello = match wait_hello(conn, stop) {
        Ok(hello) => hello,
        Err(end) => return end,
    };
    tracing::info!(display = hello.display, quality = ?hello.quality, fps = hello.fps, client_os = ?hello.client_os, "hello received");
    if hello.proto_version != PROTO_VERSION {
        tracing::warn!(client = hello.proto_version, host = PROTO_VERSION, "protocol version mismatch");
        return End::Fatal(format!(
            "protocol version mismatch: client {}, host {PROTO_VERSION}; upgrade both sides",
            hello.proto_version
        ));
    }
    on_hello();
    // A sleeping display is missing from the list; wake it before listing.
    let _awake = platform.keep_display_awake();
    let displays = platform.displays().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "cannot list displays");
        Vec::new()
    });
    let ack = HelloAck {
        proto_version: PROTO_VERSION,
        displays: displays.clone(),
        permissions: platform.permissions(),
        host_os: Os::current(),
        host_version: HelloAck::tagged_version(env!("CARGO_PKG_VERSION")),
    };
    if conn.queue.send(Message::HelloAck(ack)).is_err() {
        return End::PeerClosed;
    }
    let mut media = match Media::start(platform, &hello, &displays, &conn.queue) {
        Ok(media) => media,
        Err(message) => return End::Fatal(message),
    };
    let end = message_loop(conn, platform, stop, &mut media);
    // Closing the queue first unblocks the encoder and clipboard threads even
    // when a stalled link keeps the video lane full.
    close_queue(conn, &end);
    media.stop();
    end
}

/// Waits for `Hello`, answering pings meanwhile.
fn wait_hello(conn: &Connection, stop: &Receiver<String>) -> Result<Hello, End> {
    loop {
        match next_message(conn, stop)? {
            Message::Hello(hello) => return Ok(hello),
            Message::Ping { ts_us } => {
                let _ = conn.queue.send(Message::Pong { ts_us });
            }
            other => return Err(peer_end(other).unwrap_or_else(|| End::Fatal("expected Hello".into()))),
        }
    }
}

fn message_loop(conn: &Connection, platform: &dyn Platform, stop: &Receiver<String>, media: &mut Media) -> End {
    loop {
        let msg = match next_message(conn, stop) {
            Ok(msg) => msg,
            Err(end) => return end,
        };
        media.track_link(&msg, &conn.queue);
        match msg {
            Message::Ping { ts_us } => {
                let _ = conn.queue.send(Message::Pong { ts_us });
            }
            Message::Pong { .. } | Message::VideoAck { .. } => {}
            Message::Bye { .. } | Message::Error { .. } => return peer_end(msg).expect("bye or error"),
            Message::Hello(_) | Message::HelloAck(_) | Message::VideoFrame(_) | Message::HostNotice { .. } => {
                tracing::warn!(?msg, "unexpected message ignored");
            }
            Message::SetVideo { quality, fps } => media.set_video(platform, quality, fps, &conn.queue),
            other => media.handle(other),
        }
    }
}

/// Next incoming message, or how the session ends (peer gone, stop, idle).
fn next_message(conn: &Connection, stop: &Receiver<String>) -> Result<Message, End> {
    select! {
        recv(conn.incoming) -> msg => msg.map_err(|_| End::PeerClosed),
        recv(stop) -> reason => Err(End::Stopped(reason.unwrap_or_else(|_| "server shutting down".into()))),
        default(IDLE_TIMEOUT) => Err(End::IdleTimeout),
    }
}

fn peer_end(msg: Message) -> Option<End> {
    match msg {
        Message::Bye { message } => Some(End::PeerBye(message)),
        Message::Error { message } => {
            tracing::warn!(%message, "peer reported error");
            Some(End::PeerError(message))
        }
        _ => None,
    }
}

/// Lets the writer drain (farewell included), stops the reader, and waits for
/// both threads without hanging on a peer that never closes.
fn shutdown(conn: Connection, socket: Option<&LocalStream>) {
    conn.queue.close();
    // Only the read side: the writer may still be flushing queued messages.
    if let Some(sock) = socket {
        let _ = sock.shutdown_read();
    }
    let joined = conn.join_timeout(JOIN_GRACE).or_else(|pending| match socket {
        Some(sock) => {
            tracing::warn!("peer not draining, closing connection");
            let _ = sock.shutdown();
            pending.wait(JOIN_GRACE).ok_or(())
        }
        None => Err(()),
    });
    match joined {
        Ok((r, w)) => tracing::debug!(reader = ?r.err(), writer = ?w.err(), "transport closed"),
        Err(()) => tracing::debug!("transport threads still blocked; leaving them"),
    }
}
