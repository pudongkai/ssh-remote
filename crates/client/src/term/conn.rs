//! Client side of the terminal session protocol: connects through ssh,
//! notices a dead connection, and reconnects until told to stop. After a
//! reconnect the sessions that were being watched are attached again.

use std::io::{self, BufWriter, Read, Write};
use std::process::{ChildStdin, ChildStdout};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use sshr_proto::term::client::{accept_hello, Ended, Subscriptions};
use sshr_proto::term::reconnect::{Failure, Retry};
use sshr_proto::term::{SessionInfo, TermHello, TermHelloAck, TERM_PING_INTERVAL};
use sshr_proto::{write_frame, FrameReader, ProtoError, TermMessage, IDLE_TIMEOUT};

use crate::remote::{RemoteIo, RemoteProcess};

/// Time for ssh to log in and reach the service, including the user typing a password.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a process gets to exit by itself, which tells why it failed.
const EXIT_GRACE: Duration = Duration::from_secs(3);

/// `seq` of the pings that keep the connection alive. Answers to other pings
/// are passed on: they tell the sender that everything before has arrived.
const KEEPALIVE_SEQ: u64 = 0;

/// Longest sleep of the connection loop.
const TICK: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Connecting,
    Connected(TermHelloAck),
    /// The connection is gone; another attempt follows by itself.
    Reconnecting { reason: String },
    /// Trying again would not help. No more events follow.
    Failed { failure: Failure, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    State(ConnState),
    Message(TermMessage),
}

/// Starts the process that carries the protocol, once per attempt.
pub type Connect = Box<dyn FnMut() -> Result<(RemoteProcess, RemoteIo)> + Send>;
pub type TermSink = Box<dyn Fn(TermEvent) + Send>;

#[derive(Default)]
struct Shared {
    /// Present while connected.
    outgoing: Option<Sender<TermMessage>>,
    subscriptions: Subscriptions,
    process: Option<RemoteProcess>,
    stopped: bool,
}

/// Handle of a connection that keeps itself up. Dropping it disconnects.
pub struct TermClient {
    shared: Arc<Mutex<Shared>>,
    /// Dropped to end the waiting between two attempts.
    _stop: Sender<()>,
}

impl TermClient {
    pub fn start(connect: Connect, hello: TermHello, sink: TermSink) -> TermClient {
        let shared = Arc::<Mutex<Shared>>::default();
        let (stop_tx, stop) = unbounded();
        let mut supervisor = Supervisor { shared: shared.clone(), connect, hello, sink, stop };
        thread::Builder::new().name("sshr-term-conn".into()).spawn(move || supervisor.run()).expect("spawn connection thread");
        TermClient { shared, _stop: stop_tx }
    }

    /// Sends `msg` if connected and returns whether it was. An `Attach` is
    /// remembered either way and takes effect with the next connection.
    pub fn send(&self, msg: TermMessage) -> bool {
        let mut shared = lock(&self.shared);
        shared.subscriptions.on_request(&msg);
        shared.outgoing.as_ref().is_some_and(|outgoing| outgoing.send(msg).is_ok())
    }
}

impl Drop for TermClient {
    fn drop(&mut self) {
        let mut shared = lock(&self.shared);
        shared.stopped = true;
        shared.outgoing = None;
        if let Some(process) = &shared.process {
            process.kill();
        }
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the reader thread passes on.
enum Incoming {
    /// The service answered; frames follow.
    Magic,
    Message(TermMessage),
    End(Option<ProtoError>),
}

struct Supervisor {
    shared: Arc<Mutex<Shared>>,
    connect: Connect,
    hello: TermHello,
    sink: TermSink,
    stop: Receiver<()>,
}

impl Supervisor {
    fn run(&mut self) {
        self.report(ConnState::Connecting);
        let mut retry = Retry::default();
        loop {
            let started = Instant::now();
            let (ended, connected_for) = self.connect_once();
            if lock(&self.shared).stopped {
                return;
            }
            tracing::warn!(failure = ?ended.failure, message = ended.message, ?connected_for, "connection ended");
            if !ended.failure.should_retry() {
                self.report(ConnState::Failed { failure: ended.failure, message: ended.message });
                return;
            }
            self.report(ConnState::Reconnecting { reason: ended.message });
            let wait = retry.next(started.elapsed(), connected_for);
            if self.stop.recv_timeout(wait) == Err(RecvTimeoutError::Disconnected) {
                return;
            }
        }
    }

    fn report(&self, state: ConnState) {
        (self.sink)(TermEvent::State(state));
    }

    /// Runs one connection to its end; also returns how long it was usable.
    fn connect_once(&mut self) -> (Ended, Duration) {
        let (process, io) = match (self.connect)() {
            Ok(started) => started,
            Err(e) => return (Ended::disconnected(format!("{e:#}")), Duration::ZERO),
        };
        {
            let mut shared = lock(&self.shared);
            if shared.stopped {
                process.kill();
            }
            shared.process = Some(process.clone());
        }
        let RemoteIo { stdin, stdout, stderr_pump } = io;
        let last_data = Arc::new(Mutex::new(Instant::now()));
        let incoming = spawn_reader(Timestamped { inner: stdout, last_data: last_data.clone() });
        let result = match await_service(&incoming) {
            Ok(()) => {
                let connected = Instant::now();
                let ended = self.talk(&incoming, stdin, &last_data);
                process.kill();
                process.finish(EXIT_GRACE);
                (ended, connected.elapsed())
            }
            Err(Some(ended)) => {
                process.kill();
                process.finish(EXIT_GRACE);
                (ended, Duration::ZERO)
            }
            Err(None) => {
                drop(stdin);
                process.finish(EXIT_GRACE);
                let _ = stderr_pump.join();
                (explain_exit(process.exit_code(), &process.stderr_tail().lines()), Duration::ZERO)
            }
        };
        let mut shared = lock(&self.shared);
        shared.outgoing = None;
        shared.process = None;
        result
    }

    /// Exchanges messages until the connection ends.
    fn talk(&self, incoming: &Receiver<Incoming>, stdin: ChildStdin, last_data: &Mutex<Instant>) -> Ended {
        let outgoing = spawn_writer(stdin);
        let _ = outgoing.send(TermMessage::Hello(self.hello.clone()));
        let mut phase = Phase::Greeting;
        let mut next_ping = Instant::now() + TERM_PING_INTERVAL;
        loop {
            match incoming.recv_timeout(TICK) {
                Ok(Incoming::Message(msg)) => {
                    if let Err(ended) = self.receive(msg, &mut phase, &outgoing) {
                        return ended;
                    }
                }
                Ok(Incoming::Magic) | Err(RecvTimeoutError::Timeout) => {}
                Ok(Incoming::End(error)) => {
                    let detail = error.map(|e| format!("：{e}")).unwrap_or_default();
                    return Ended::disconnected(format!("连接已断开{detail}"));
                }
                Err(RecvTimeoutError::Disconnected) => return Ended::disconnected("连接已断开"),
            }
            let silent_for = last_data.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
            if silent_for > IDLE_TIMEOUT {
                return Ended::disconnected("网络没有响应");
            }
            if Instant::now() >= next_ping {
                let _ = outgoing.send(TermMessage::Ping { seq: KEEPALIVE_SEQ });
                next_ping = Instant::now() + TERM_PING_INTERVAL;
            }
        }
    }

    fn receive(&self, msg: TermMessage, phase: &mut Phase, outgoing: &Sender<TermMessage>) -> Result<(), Ended> {
        match (*phase, &msg) {
            (Phase::Greeting, _) => {
                let ack = accept_hello(msg)?;
                tracing::info!(host_version = ack.host_version, "session service connected");
                *phase = Phase::Listing;
                lock(&self.shared).outgoing = Some(outgoing.clone());
                self.report(ConnState::Connected(ack));
                let _ = outgoing.send(TermMessage::ListSessions);
                return Ok(());
            }
            (Phase::Listing, TermMessage::Sessions(list)) => {
                *phase = Phase::Ready;
                self.reattach(list, outgoing);
            }
            (_, TermMessage::Pong { seq: KEEPALIVE_SEQ }) => return Ok(()),
            _ => lock(&self.shared).subscriptions.on_message(&msg),
        }
        (self.sink)(TermEvent::Message(msg));
        Ok(())
    }

    /// Attaches the watched sessions the host still has a screen for.
    fn reattach(&self, list: &[SessionInfo], outgoing: &Sender<TermMessage>) {
        for attach in lock(&self.shared).subscriptions.reattach(list) {
            let _ = outgoing.send(attach);
        }
    }
}

/// Progress of one connection.
#[derive(Debug, Clone, Copy)]
enum Phase {
    /// Waiting for the reply to `Hello`.
    Greeting,
    /// Waiting for the session list, after which sessions are attached again.
    Listing,
    Ready,
}

/// Waits for the service's first bytes. `Err(None)` means the process ended
/// before that, and its exit status and stderr tell why.
fn await_service(incoming: &Receiver<Incoming>) -> Result<(), Option<Ended>> {
    match incoming.recv_timeout(LOGIN_TIMEOUT) {
        Ok(Incoming::Magic) => Ok(()),
        Ok(Incoming::End(Some(ProtoError::WrongChannel))) => Err(Some(Ended::wrong_channel())),
        Err(RecvTimeoutError::Timeout) => Err(Some(Ended::disconnected("登录超时"))),
        Ok(_) | Err(RecvTimeoutError::Disconnected) => Err(None),
    }
}

/// Why ssh, or the remote command, exited without reaching the service.
fn explain_exit(code: Option<i32>, stderr: &[String]) -> Ended {
    /// ssh's own exit status for connection and login problems.
    const SSH_FAILED: i32 = 255;
    let has = |needle: &str| stderr.iter().any(|line| line.contains(needle));
    if has("REMOTE HOST IDENTIFICATION HAS CHANGED") || has("Host key verification failed") {
        return Ended::new(Failure::HostKeyMismatch, "被控端的主机密钥没有确认，或和以前记录的不一致");
    }
    if code == Some(SSH_FAILED) && (has("Permission denied") || has("Too many authentication failures")) {
        let last = stderr.iter().rev().find(|line| !line.trim().is_empty()).cloned().unwrap_or_default();
        return Ended::new(Failure::AuthFailed, format!("登录失败，请检查用户名、密钥或密码（{last}）"));
    }
    Ended::before_service(code, stderr)
}

/// Records when the last bytes arrived. A large message can take longer than
/// the idle limit, so complete messages would be too coarse.
struct Timestamped {
    inner: ChildStdout,
    last_data: Arc<Mutex<Instant>>,
}

impl Read for Timestamped {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        *self.last_data.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        Ok(n)
    }
}

/// Decodes the stream on a thread, which ends when the process closes it.
fn spawn_reader(stdout: Timestamped) -> Receiver<Incoming> {
    let (tx, rx) = unbounded();
    let read = move || {
        let mut reader = FrameReader::<_, TermMessage>::for_messages(stdout);
        if let Err(e) = reader.find_magic() {
            let _ = tx.send(Incoming::End(Some(e)));
            return;
        }
        let _ = tx.send(Incoming::Magic);
        loop {
            let next = match reader.read_message() {
                Ok(Some(msg)) => Incoming::Message(msg),
                Ok(None) => Incoming::End(None),
                Err(e) => Incoming::End(Some(e)),
            };
            let ended = matches!(next, Incoming::End(_));
            if tx.send(next).is_err() || ended {
                return;
            }
        }
    };
    thread::Builder::new().name("sshr-term-read".into()).spawn(read).expect("spawn reader thread");
    rx
}

/// Writes messages on a thread, so a stalled network never blocks the caller.
/// Closes the process's stdin once every sender is gone.
fn spawn_writer(stdin: ChildStdin) -> Sender<TermMessage> {
    let (tx, rx) = unbounded::<TermMessage>();
    let write = move || {
        let mut out = BufWriter::new(stdin);
        for msg in &rx {
            let written = write_frame(&mut out, &msg).and_then(|()| if rx.is_empty() { Ok(out.flush()?) } else { Ok(()) });
            if let Err(e) = written {
                tracing::debug!(error = %e, "writing to the host ended");
                return;
            }
        }
    };
    thread::Builder::new().name("sshr-term-write".into()).spawn(write).expect("spawn writer thread");
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(String::from).collect()
    }

    #[test]
    fn exits_are_explained() {
        let cases = [
            (Some(255), "me@box: Permission denied (publickey,password).", Failure::AuthFailed),
            (Some(255), "Host key verification failed.", Failure::HostKeyMismatch),
            (Some(127), "sshr: 被控端未安装 SSHRemote.app", Failure::HostTooOld),
            (Some(255), "ssh: connect to host box port 22: Connection refused", Failure::Disconnected),
        ];
        for (code, stderr, failure) in cases {
            assert_eq!(explain_exit(code, &lines(stderr)).failure, failure, "{stderr}");
        }
    }

    /// A host that answers the handshake and then goes quiet, like a network
    /// that disappears without closing the connection.
    #[cfg(unix)]
    #[test]
    fn silent_connection_is_dropped_and_retried() {
        use crate::remote::TransportCommand;
        use sshr_proto::term::ClientKind;
        use sshr_proto::write_magic_for;

        let dir = tempfile::tempdir().unwrap();
        let stream = dir.path().join("stream");
        let ack = TermHelloAck { proto_version: 1, host_version: "x".into(), home_dir: "/".into(), user: "me".into() };
        let mut bytes = Vec::new();
        write_magic_for::<TermMessage, _>(&mut bytes).unwrap();
        write_frame(&mut bytes, &TermMessage::HelloAck(ack.clone())).unwrap();
        for seq in [KEEPALIVE_SEQ, 7] {
            write_frame(&mut bytes, &TermMessage::Pong { seq }).unwrap();
        }
        std::fs::write(&stream, bytes).unwrap();
        let script = format!("cat '{}'; exec sleep 100", stream.display());
        let command = TransportCommand::new("sh", vec!["-c".into(), script]);
        let connect: Connect = Box::new(move || RemoteProcess::spawn_quiet(&command, &[]));
        let (tx, events) = unbounded();
        let client = TermClient::start(connect, TermHello::new("test", ClientKind::Cli), Box::new(move |e| drop(tx.send(e))));
        let next = |within: u64| match events.recv_timeout(Duration::from_secs(within)).unwrap() {
            TermEvent::State(state) => state,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(next(5), ConnState::Connecting);
        assert_eq!(next(5), ConnState::Connected(ack.clone()));
        // Only the answer to a ping of the user interface is passed on.
        let answer = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(answer, TermEvent::Message(TermMessage::Pong { seq: 7 }));
        let start = Instant::now();
        assert!(matches!(next(20), ConnState::Reconnecting { .. }));
        let took = start.elapsed();
        assert!(took > Duration::from_secs(13) && took < Duration::from_secs(18), "{took:?}");
        assert_eq!(next(5), ConnState::Connected(ack));
        drop(client);
    }
}
