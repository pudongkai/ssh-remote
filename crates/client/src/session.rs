//! One protocol session: handshake, message loop, heartbeat and shutdown.
//! Runs on its own thread and reports to the UI through an event callback.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{bounded, select, Receiver, Sender, TrySendError};
use sshr_clipboard::ClipboardSync;
use sshr_proto::{
    time, Connection, DisplayInfo, FrameReader, Hello, HelloAck, Message, NoticeKind, Os, Permissions, ProtoError, SendQueue,
    VideoFrame, IDLE_TIMEOUT, PING_INTERVAL, PROTO_VERSION,
};

use crate::decode::{spawn_decoder, FrameSlot, KeyframeGate};
use crate::remote::{RemoteIo, RemoteProcess, TransportCommand};

/// Upper bound on the loop's sleep, so idle checks and pings stay timely.
pub const TICK: Duration = Duration::from_millis(100);

/// Encoded frames waiting for the decoder. When full, the session drops frames
/// up to the next keyframe and requests one: every frame that reaches the
/// decoder is decoded (P-frames depend on all earlier ones), but a decoder that
/// falls behind skips ahead instead of letting latency grow.
const DECODE_BACKLOG: usize = 8;

/// How long the remote process gets to exit on its own after we close its stdin.
const EXIT_GRACE: Duration = Duration::from_secs(3);

/// How long shutdown waits for the connection's reader and writer threads.
const JOIN_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub enum EndReason {
    LocalQuit,
    RemoteBye(String),
    RemoteError(String),
    IdleTimeout,
    ConnectionLost(String),
    HandshakeFailed(String),
    /// The remote command exited without writing a single byte to stdout.
    NoOutput,
}

impl EndReason {
    /// Whether the session ended by request of either side rather than a failure.
    pub fn is_clean(&self) -> bool {
        matches!(self, EndReason::LocalQuit | EndReason::RemoteBye(_))
    }

    fn remote_closed(&self) -> bool {
        matches!(self, EndReason::RemoteBye(_) | EndReason::RemoteError(_) | EndReason::ConnectionLost(_))
    }
}

impl fmt::Display for EndReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EndReason::LocalQuit => write!(f, "closed by user"),
            EndReason::RemoteBye(m) => write!(f, "remote closed the session: {m}"),
            EndReason::RemoteError(m) => write!(f, "remote error: {m}"),
            EndReason::IdleTimeout => write!(f, "no data from remote for {}s", IDLE_TIMEOUT.as_secs()),
            EndReason::ConnectionLost(m) => write!(f, "connection lost: {m}"),
            EndReason::HandshakeFailed(m) => write!(f, "handshake failed: {m}"),
            EndReason::NoOutput => write!(f, "handshake failed: no output from remote"),
        }
    }
}

/// Handshake result handed to the UI.
#[derive(Clone)]
pub struct Connected {
    pub display: DisplayInfo,
    pub permissions: Permissions,
    /// Decides whether modifier keys are swapped before sending.
    pub host_os: Os,
    /// Queue for input events.
    pub input: SendQueue,
}

pub enum Event {
    Connected(Connected),
    /// A frame with this sequence number was decoded into the slot.
    Frame(u64),
    Rtt(Duration),
    /// The host reported a temporary capture state change.
    Notice(NoticeKind),
    Ended(EndReason),
}

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Session {
    stop: Sender<()>,
    done: Receiver<EndReason>,
    thread: JoinHandle<()>,
    process: RemoteProcess,
    /// Set once the handshake completes; before that `stop` kills the process.
    connected: Arc<AtomicBool>,
}

impl Session {
    /// Spawns the transport process and the session thread.
    pub fn start(
        command: TransportCommand,
        env: &[(String, std::ffi::OsString)],
        hello: Hello,
        slot: Arc<FrameSlot>,
        clipboard: Box<dyn ClipboardSync>,
        sink: EventSink,
    ) -> Result<Session> {
        let (process, io) = RemoteProcess::spawn(&command, env)?;
        let (stop, stop_rx) = bounded(1);
        let (done_tx, done) = bounded(1);
        let connected = Arc::new(AtomicBool::new(false));
        let ctx = SessionCtx {
            process: process.clone(),
            hello,
            slot,
            clipboard,
            sink,
            stop: stop_rx,
            connected: connected.clone(),
        };
        let thread = thread::Builder::new()
            .name("sshr-session".into())
            .spawn(move || {
                let reason = ctx.run(io);
                let _ = done_tx.send(reason);
            })
            .expect("spawn session thread");
        Ok(Session { stop, done, thread, process, connected })
    }

    /// The transport process, whose stderr tail and exit code are complete once `stop` returns.
    pub fn process(&self) -> RemoteProcess {
        self.process.clone()
    }

    /// Ends the session (sends `Bye`, closes stdin, reaps the process) and returns why it ended.
    /// A stop requested by the user ends as `LocalQuit`, even during connection setup.
    pub fn stop(self) -> EndReason {
        let _ = self.stop.try_send(());
        if !self.connected.load(Ordering::Acquire) {
            // The session thread may be blocked reading the stream header (ssh
            // still connecting); there is nobody to say Bye to yet.
            tracing::info!("stopping before the handshake finished, killing transport process");
            self.process.kill();
        }
        let mut done = self.done.recv_timeout(EXIT_GRACE * 2);
        if done.is_err() {
            tracing::warn!("session did not stop in time, killing transport process");
            self.process.kill();
            done = self.done.recv_timeout(EXIT_GRACE * 2);
        }
        match done {
            Ok(reason) => {
                let _ = self.thread.join();
                reason
            }
            Err(_) => {
                tracing::warn!("session thread still running at exit");
                EndReason::LocalQuit
            }
        }
    }
}

struct SessionCtx {
    process: RemoteProcess,
    hello: Hello,
    slot: Arc<FrameSlot>,
    clipboard: Box<dyn ClipboardSync>,
    sink: EventSink,
    stop: Receiver<()>,
    connected: Arc<AtomicBool>,
}

impl SessionCtx {
    fn run(mut self, io: RemoteIo) -> EndReason {
        let RemoteIo { stdin, stdout, stderr_pump } = io;
        let mut reader = FrameReader::new(stdout);
        let reason = match reader.find_magic() {
            Err(e) => {
                drop(stdin);
                let reason = match e {
                    ProtoError::MagicNotFound { scanned: 0 } => EndReason::NoOutput,
                    e => EndReason::HandshakeFailed(format!("no sshr stream from remote: {e}")),
                };
                // Reaped first: the UI decides from the exit code whether to
                // retry with the Windows command at once.
                self.process.finish(EXIT_GRACE);
                self.end(reason)
            }
            Ok(skipped) => {
                tracing::info!(skipped_bytes = skipped, "found stream header");
                let conn = Connection::spawn(reader, stdin);
                let reason = self.run_connected(&conn);
                shutdown(conn, &self.process, &reason);
                reason
            }
        };
        let _ = stderr_pump.join();
        reason
    }

    /// Logs the reason and tells the UI right away, before the slower shutdown.
    /// A pending stop request wins: the failure it caused (killed process,
    /// closed stream) is a consequence of the user quitting.
    fn end(&self, reason: EndReason) -> EndReason {
        let reason = if reason != EndReason::LocalQuit && self.stop.try_recv().is_ok() {
            tracing::debug!(%reason, "ended while stopping");
            EndReason::LocalQuit
        } else {
            reason
        };
        if reason.is_clean() {
            tracing::info!(%reason, "session ended");
        } else {
            tracing::error!(%reason, "session ended");
        }
        (self.sink)(Event::Ended(reason.clone()));
        reason
    }

    fn run_connected(&mut self, conn: &Connection) -> EndReason {
        let ack = match handshake(conn, &self.hello, &self.stop) {
            Ok(ack) => ack,
            Err(reason) => return self.end(reason),
        };
        self.connected.store(true, Ordering::Release);
        let screen = ack.displays[self.hello.display as usize].clone();
        tracing::info!(
            display = ?screen,
            permissions = ?ack.permissions,
            displays = ack.displays.len(),
            host_os = ?ack.host_os,
            host_version = %ack.host_version,
            "connected"
        );
        if !ack.permissions.screen || !ack.permissions.accessibility {
            tracing::warn!(permissions = ?ack.permissions, "remote is missing permissions; video or input may not work");
        }
        // Before the UI learns of the connection, so that no input precedes it.
        let confirm_video = announce_video_ack(conn, &ack);
        let input = conn.queue.clone();
        let connected = Connected { display: screen, permissions: ack.permissions, host_os: ack.host_os, input };
        (self.sink)(Event::Connected(connected));

        let (video_tx, video_rx) = bounded(DECODE_BACKLOG);
        let sink = self.sink.clone();
        let decoder = spawn_decoder(video_rx, self.slot.clone(), conn.queue.clone(), move |seq| sink(Event::Frame(seq)));
        self.clipboard.start(conn.queue.clone());
        let reason = self.message_loop(conn, video_tx, confirm_video);
        self.clipboard.stop();
        let reason = self.end(reason);
        let _ = decoder.join();
        reason
    }

    fn message_loop(&mut self, conn: &Connection, video: Sender<VideoFrame>, confirm_video: bool) -> EndReason {
        let mut state = LoopState::new(confirm_video);
        loop {
            let now = Instant::now();
            if now.duration_since(state.last_rx) > IDLE_TIMEOUT {
                return EndReason::IdleTimeout;
            }
            if now >= state.next_ping {
                let _ = conn.queue.send(Message::Ping { ts_us: time::now_us() });
                state.next_ping = now + PING_INTERVAL;
            }
            select! {
                recv(self.stop) -> _ => return EndReason::LocalQuit,
                recv(conn.incoming) -> msg => {
                    let Ok(msg) = msg else {
                        return EndReason::ConnectionLost("remote closed the stream".into());
                    };
                    state.last_rx = Instant::now();
                    if let Some(reason) = self.handle(msg, conn, &video, &mut state) {
                        return reason;
                    }
                }
                default(TICK) => {}
            }
        }
    }

    fn handle(&mut self, msg: Message, conn: &Connection, video: &Sender<VideoFrame>, state: &mut LoopState) -> Option<EndReason> {
        match msg {
            Message::VideoFrame(frame) => return receive_video(frame, video, &conn.queue, state),
            Message::Pong { ts_us } => (self.sink)(Event::Rtt(Duration::from_micros(time::elapsed_us(ts_us)))),
            Message::Ping { ts_us } => {
                let _ = conn.queue.send(Message::Pong { ts_us });
            }
            Message::ClipboardChunk(chunk) => self.clipboard.on_remote_chunk(chunk),
            Message::HostNotice { kind } => {
                tracing::info!(?kind, "host notice");
                (self.sink)(Event::Notice(kind));
            }
            Message::Error { message } => return Some(EndReason::RemoteError(message)),
            Message::Bye { message } => return Some(EndReason::RemoteBye(message)),
            other => tracing::debug!(msg = ?other, "ignoring unexpected message"),
        }
        None
    }
}

struct LoopState {
    last_rx: Instant,
    next_ping: Instant,
    gate: KeyframeGate,
    /// Whether the host wants every frame confirmed with `VideoAck`.
    confirm_video: bool,
}

impl LoopState {
    fn new(confirm_video: bool) -> Self {
        let now = Instant::now();
        LoopState { last_rx: now, next_ping: now, gate: KeyframeGate::default(), confirm_video }
    }
}

/// Tells a host that supports it that this client confirms video frames, and
/// returns whether it does. Must send the first message after the handshake.
fn announce_video_ack(conn: &Connection, ack: &HelloAck) -> bool {
    let supported = ack.supports_video_ack();
    if supported {
        let _ = conn.queue.send(Message::VideoAck { next_seq: 0 });
        tracing::info!("video confirmation enabled");
    } else {
        tracing::info!(host_version = %ack.host_version, "video confirmation disabled: not supported by this host version");
    }
    supported
}

/// Confirms a frame and passes it on. The confirmation does not wait for the
/// decoder and covers frames that are then dropped: the host measures the link.
fn receive_video(frame: VideoFrame, video: &Sender<VideoFrame>, queue: &SendQueue, state: &mut LoopState) -> Option<EndReason> {
    if state.confirm_video {
        let _ = queue.send(frame.ack());
    }
    forward_video(frame, video, queue, &mut state.gate)
}

/// Passes a frame to the decoder; on backlog overflow drops up to the next keyframe.
fn forward_video(frame: VideoFrame, video: &Sender<VideoFrame>, queue: &SendQueue, gate: &mut KeyframeGate) -> Option<EndReason> {
    if !gate.admit(frame.keyframe) {
        gate.request_if_due(queue, "decoder backlog");
        return None;
    }
    match video.try_send(frame) {
        Ok(()) => None,
        Err(TrySendError::Full(frame)) => {
            tracing::warn!(seq = frame.seq, "decoder falling behind, skipping to next keyframe");
            gate.broken();
            gate.request_if_due(queue, "decoder backlog");
            None
        }
        Err(TrySendError::Disconnected(_)) => Some(EndReason::ConnectionLost("video decoder stopped".into())),
    }
}

/// Sends `Hello` and waits for a valid `HelloAck`.
fn handshake(conn: &Connection, hello: &Hello, stop: &Receiver<()>) -> Result<HelloAck, EndReason> {
    tracing::info!(?hello, "sending hello");
    let _ = conn.queue.send(Message::Hello(hello.clone()));
    let msg = select! {
        recv(stop) -> _ => return Err(EndReason::LocalQuit),
        recv(conn.incoming) -> msg => msg.map_err(|_| EndReason::ConnectionLost("closed during handshake".into()))?,
        default(IDLE_TIMEOUT) => return Err(EndReason::HandshakeFailed("no reply to hello".into())),
    };
    let ack = match msg {
        Message::HelloAck(ack) => ack,
        Message::Error { message } => return Err(EndReason::RemoteError(message)),
        Message::Bye { message } => return Err(EndReason::RemoteBye(message)),
        other => return Err(EndReason::HandshakeFailed(format!("unexpected reply {other:?}"))),
    };
    check_ack(&ack, hello.display).map_err(EndReason::HandshakeFailed)?;
    Ok(ack)
}

fn check_ack(ack: &HelloAck, display: u32) -> Result<(), String> {
    if ack.proto_version != PROTO_VERSION {
        return Err(format!("protocol version mismatch: remote {} local {PROTO_VERSION}", ack.proto_version));
    }
    if display as usize >= ack.displays.len() {
        return Err(format!("display {display} not found, remote has {}", ack.displays.len()));
    }
    Ok(())
}

/// Says `Bye`, closes stdin, lets the process exit and joins the I/O threads.
fn shutdown(conn: Connection, process: &RemoteProcess, reason: &EndReason) {
    if !reason.remote_closed() {
        let _ = conn.queue.send(Message::Bye { message: reason.to_string() });
    }
    // Writer drains, then drops the child's stdin, which ends the remote session.
    conn.queue.close();
    process.finish(EXIT_GRACE);
    // The reader only returns at EOF; a grandchild that survived the kill could
    // keep stdout open, so do not wait forever.
    match conn.join_timeout(JOIN_GRACE) {
        Ok((r, w)) => tracing::debug!(reader = ?r, writer = ?w, "connection threads finished"),
        Err(_) => tracing::warn!("connection threads did not finish"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ack(version: u32, displays: usize) -> HelloAck {
        let d = DisplayInfo { id: 1, width_pt: 1280, height_pt: 720, scale: 1.0 };
        HelloAck {
            proto_version: version,
            displays: vec![d; displays],
            permissions: Permissions::default(),
            host_os: Os::MacOs,
            host_version: "0.0.0".into(),
        }
    }

    #[test]
    fn ack_checks() {
        assert!(check_ack(&ack(PROTO_VERSION, 1), 0).is_ok());
        assert!(check_ack(&ack(PROTO_VERSION, 1), 1).is_err());
        assert!(check_ack(&ack(PROTO_VERSION + 1, 1), 0).is_err());
    }

    /// Confirmations queued for three frames when the decoder takes only one.
    fn confirmations(confirm_video: bool) -> Vec<Message> {
        let (queue, sent) = sshr_proto::send_queue();
        let (video, decoder) = bounded(1);
        let mut state = LoopState::new(confirm_video);
        for seq in 0..3 {
            let frame = VideoFrame { seq, capture_ts_us: 0, keyframe: seq == 0, width: 2, height: 2, data: vec![0] };
            assert_eq!(receive_video(frame, &video, &queue, &mut state), None);
        }
        assert_eq!(decoder.len(), 1);
        std::iter::from_fn(|| sent.try_recv()).filter(|m| matches!(m, Message::VideoAck { .. })).collect()
    }

    #[test]
    fn dropped_frames_are_confirmed_too() {
        let all: Vec<_> = (1..=3).map(|next_seq| Message::VideoAck { next_seq }).collect();
        assert_eq!(confirmations(true), all);
        assert_eq!(confirmations(false), []);
    }

    #[cfg(unix)]
    struct NoClipboard;

    #[cfg(unix)]
    impl ClipboardSync for NoClipboard {
        fn on_remote_chunk(&mut self, _chunk: sshr_proto::ClipboardChunk) {}
    }

    #[cfg(unix)]
    fn start(program: &str, args: &[&str]) -> (Session, Receiver<Event>) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let sink: EventSink = Arc::new(move |e| {
            let _ = tx.send(e);
        });
        let command = TransportCommand::new(program, args.iter().map(|a| a.to_string()).collect());
        let session = Session::start(command, &[], Hello::new(0, sshr_proto::Quality::default(), 0), Arc::default(), Box::new(NoClipboard), sink).unwrap();
        (session, rx)
    }

    /// The remote never sends the stream header (e.g. ssh still connecting).
    #[cfg(unix)]
    #[test]
    fn stop_before_handshake_kills_promptly_and_counts_as_local_quit() {
        let (session, events) = start("sleep", &["30"]);
        thread::sleep(Duration::from_millis(200));
        let begin = Instant::now();
        let reason = session.stop();
        assert!(begin.elapsed() < Duration::from_secs(2), "stop took {:?}", begin.elapsed());
        assert_eq!(reason, EndReason::LocalQuit);
        assert!(reason.is_clean());
        assert!(matches!(events.try_recv(), Ok(Event::Ended(EndReason::LocalQuit))));
    }

    #[cfg(unix)]
    #[test]
    fn remote_without_stream_is_still_a_failure() {
        let (session, events) = start("echo", &["hello"]);
        let ended = events.recv_timeout(Duration::from_secs(5)).expect("session ends by itself");
        assert!(matches!(ended, Event::Ended(EndReason::HandshakeFailed(_))));
        assert!(matches!(session.stop(), EndReason::HandshakeFailed(_)));
    }

    #[cfg(unix)]
    #[test]
    fn remote_without_output_is_no_output() {
        let (session, events) = start("sh", &["-c", "exit 1"]);
        let ended = events.recv_timeout(Duration::from_secs(5)).expect("session ends by itself");
        assert!(matches!(ended, Event::Ended(EndReason::NoOutput)));
        assert_eq!(session.stop(), EndReason::NoOutput);
    }

    #[test]
    fn clean_reasons() {
        assert!(EndReason::LocalQuit.is_clean());
        assert!(EndReason::RemoteBye("x".into()).is_clean());
        assert!(!EndReason::IdleTimeout.is_clean());
    }
}
