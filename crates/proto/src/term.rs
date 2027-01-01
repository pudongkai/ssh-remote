//! Terminal session protocol, spoken between a client and `sshr host sessiond`.
//!
//! It uses the same framing as the remote desktop protocol but its own magic
//! and version, over its own SSH connection. The host writes the magic first;
//! the client answers with `TermMessage::Hello`.

pub mod client;

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::WireMessage;

/// Bumped on any incompatible change to `TermMessage`.
pub const TERM_PROTO_VERSION: u32 = 1;

/// Sent by the session service before its first frame.
pub const TERM_MAGIC: [u8; 6] = *b"SSHT\x00\x01";

/// Client sends `Ping` at this interval. The connection counts as lost after
/// `IDLE_TIMEOUT` without any incoming data.
pub const TERM_PING_INTERVAL: Duration = Duration::from_secs(5);

/// Sessions that may run at the same time.
pub const MAX_RUNNING_SESSIONS: usize = 20;

/// Finished sessions kept in the list; the oldest go first.
pub const MAX_FINISHED_SESSIONS: usize = 50;

/// Max bytes of one `Input`.
pub const MAX_INPUT_LEN: usize = 64 * 1024;

/// Scrollback lines kept per session and carried by a `Snapshot`.
pub const SCROLLBACK_LINES: usize = 5000;

/// A `Snapshot` drops its oldest history lines to stay within this size.
pub const MAX_SNAPSHOT_LEN: usize = 4 * 1024 * 1024;

/// Every `Snapshot` starts with this: full reset, then clear the scrollback.
/// A client drawing into the user's own terminal may leave it out.
pub const SNAPSHOT_RESET: &str = "\x1bc\x1b[3J";

/// Max subdirectories in one `Dirs`.
pub const MAX_DIR_ENTRIES: usize = 500;

/// Every message of the terminal session protocol. C→H = client to host,
/// H→C = host to client. New variants go at the end; `Hello` stays variant 0
/// with `proto_version` as its first field, so any version can read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TermMessage {
    /// C→H: first message.
    Hello(TermHello),
    /// H→C: reply to `Hello`.
    HelloAck(TermHelloAck),
    /// C→H: answered by `Sessions`.
    ListSessions,
    /// H→C
    Sessions(Vec<SessionInfo>),
    /// C→H: answered by `History`.
    ListHistory,
    /// H→C: past Claude Code sessions, newest first.
    History(Vec<HistoryItem>),
    /// C→H: answered by `Dirs`. Without `path` only the recent project
    /// directories are returned.
    ListDirs { path: Option<String> },
    /// H→C: `entries` are names of the subdirectories of `path`.
    Dirs { recent: Vec<String>, path: Option<String>, entries: Vec<String> },
    /// C→H: starts a session and subscribes to it. `resume` is the Claude
    /// session to continue. Answered by `Created`, then `Snapshot`.
    Create { kind: SessionKind, cwd: String, resume: Option<String>, cols: u16, rows: u16 },
    /// H→C
    Created(SessionInfo),
    /// C→H: subscribes to a session. Answered by `Snapshot`, then `Output`s.
    Attach { id: u64, cols: u16, rows: u16 },
    /// C→H: ends the subscription.
    Detach { id: u64 },
    /// C→H: bytes for the session's terminal, at most `MAX_INPUT_LEN`.
    Input {
        id: u64,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    /// C→H: new terminal size of this client.
    Resize { id: u64, cols: u16, rows: u16 },
    /// C→H: starts a finished session again and subscribes to it. Answered by
    /// `Created`, then `Snapshot`.
    Restart { id: u64 },
    /// C→H: ends the session and removes it from the list.
    Close { id: u64 },
    /// H→C: terminal output of a subscribed session.
    Output {
        id: u64,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    /// H→C: control sequences that rebuild history, screen and modes, starting
    /// with `SNAPSHOT_RESET`. Replaces everything received before.
    Snapshot {
        id: u64,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    /// H→C, to every connection: a session was created or its info changed.
    SessionChanged(SessionInfo),
    /// H→C, to every connection: a session was closed.
    Removed { id: u64 },
    /// C→H
    Ping { seq: u64 },
    /// H→C: echoes the `seq` of the matching `Ping`.
    Pong { seq: u64 },
    /// H→C: a request failed. The host closes the connection only after
    /// `VersionMismatch`.
    Error { code: ErrorCode, message: String },
    // The host takes the messages below only if `client::supports_external`
    // holds for its version, and sends its own only to clients that asked.
    /// C→H: answered by `ExternalSessions`, which then follows every change
    /// until the connection ends.
    WatchExternal,
    /// C→H: answered by `Progress`, which then follows the process. Replaces
    /// the process this connection watched before.
    OpenProgress { process: ExternalProcess },
    /// C→H: ends `Progress`.
    CloseProgress,
    /// C→H: ends `process`, which the user agreed to, then resumes its Claude
    /// session here and subscribes to it. Answered by `Created`, then
    /// `Snapshot`, or by `TakeOverFailed`.
    TakeOver { claude_session_id: String, process: ExternalProcess, cols: u16, rows: u16 },
    /// H→C: the complete list each time.
    ExternalSessions(Vec<ExternalSession>),
    /// H→C: `reset` means that `items` replace everything received before.
    Progress { process: ExternalProcess, reset: bool, state: ProgressState, items: Vec<ProgressItem> },
    /// H→C: `message` tells the user why.
    TakeOverFailed { claude_session_id: String, message: String },
}

impl WireMessage for TermMessage {
    const MAGIC: [u8; 6] = TERM_MAGIC;
    const PROTO_VERSION: u32 = TERM_PROTO_VERSION;

    fn placeholder_hello(proto_version: u32) -> Self {
        TermMessage::Hello(TermHello { proto_version, client_name: String::new(), client_kind: ClientKind::Desktop })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermHello {
    pub proto_version: u32,
    /// Shown in the host's log only.
    pub client_name: String,
    pub client_kind: ClientKind,
}

impl TermHello {
    /// Builds a `TermHello` carrying the current `TERM_PROTO_VERSION`.
    pub fn new(client_name: impl Into<String>, client_kind: ClientKind) -> Self {
        TermHello { proto_version: TERM_PROTO_VERSION, client_name: client_name.into(), client_kind }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClientKind {
    Desktop,
    Cli,
    Ios,
    Android,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermHelloAck {
    pub proto_version: u32,
    /// Host package version and capability tags, see `tagged_version`.
    pub host_version: String,
    pub home_dir: String,
    pub user: String,
}

/// Capability tag for Claude sessions that run elsewhere. Tags travel in the
/// version text because older clients only log it, while a new field or
/// message would break them.
const EXTERNAL_SESSIONS_TAG: &str = "external-sessions";

impl TermHelloAck {
    /// `host_version` text of a host that takes the messages from
    /// `WatchExternal` on, e.g. `1.2.3+external-sessions`.
    pub fn tagged_version(version: &str) -> String {
        format!("{version}+{EXTERNAL_SESSIONS_TAG}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionKind {
    Claude,
    Shell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionState {
    Running,
    Exited { code: i32 },
    /// Was running when the session service stopped; only its info is left.
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: u64,
    pub kind: SessionKind,
    /// Absolute path.
    pub cwd: String,
    /// Uuid of the Claude Code session; `None` for shells.
    pub claude_session_id: Option<String>,
    pub title: String,
    /// Unix seconds.
    pub created_at: u64,
    /// Unix seconds of the last output or input.
    pub last_active_at: u64,
    pub state: SessionState,
    pub cols: u16,
    pub rows: u16,
}

/// A Claude Code session found in `~/.claude/projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryItem {
    pub claude_session_id: String,
    pub cwd: String,
    pub title: String,
    /// Unix seconds.
    pub updated_at: u64,
    /// Running session that already uses this Claude session; clients open
    /// that one instead of resuming it a second time.
    pub active_session: Option<u64>,
}

/// One process on the host. The start time tells it from a later one with the
/// same pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExternalProcess {
    pub pid: u32,
    /// Unix seconds.
    pub started_at: u64,
}

/// A Claude Code process that was not started by the session service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSession {
    pub process: ExternalProcess,
    /// Several processes can use the same one.
    pub claude_session_id: String,
    pub title: String,
    pub cwd: String,
    /// What started it, in Claude Code's words; `cli` is a terminal.
    pub app: String,
    pub status: ExternalStatus,
    /// Running session of the service that uses the same Claude session.
    pub active_session: Option<u64>,
    /// Why `TakeOver` is not possible, for the user; `None` if it is.
    pub take_over_blocked: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExternalStatus {
    Busy,
    Idle,
    /// Waits for the user to confirm something.
    Waiting,
    Unknown,
}

/// One entry of a conversation as shown to someone who only watches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressItem {
    /// Unix seconds, 0 if unknown.
    pub at: u64,
    pub kind: ProgressKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProgressKind {
    User,
    Assistant,
    /// Name and main argument of a tool call.
    Tool,
    /// First line of a failed tool's result.
    ToolError,
    Notice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProgressState {
    Live,
    /// Nothing has been said yet.
    NoRecord,
    /// The conversation is in a format the host does not know.
    Unreadable,
    /// The process has ended; nothing more follows.
    Ended,
}

/// Kind of `TermMessage::Error`. New variants go at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ErrorCode {
    VersionMismatch,
    NoSuchSession,
    BadDirectory,
    ClaudeNotFound,
    TooManySessions,
    Io,
    /// The request does not fit the session's state or exceeds a limit.
    InvalidRequest,
}

/// Reconnect rules shared by the desktop, command line and mobile clients.
pub mod reconnect {
    use std::time::Duration;

    /// Seconds to wait before each attempt; the last entry repeats.
    const DELAYS_SECS: [u64; 6] = [0, 1, 2, 4, 8, 15];

    /// How long to wait before attempt number `attempt` (0 = the first one
    /// after the connection was lost, which starts immediately).
    pub fn delay(attempt: u32) -> Duration {
        let index = usize::try_from(attempt).unwrap_or(usize::MAX).min(DELAYS_SECS.len() - 1);
        Duration::from_secs(DELAYS_SECS[index])
    }

    /// A connection that ends sooner does not reset the growing delay.
    const STABLE_AFTER: Duration = Duration::from_secs(5);

    /// Counts the attempts since the last stable connection.
    #[derive(Debug, Default)]
    pub struct Retry {
        attempt: u32,
    }

    impl Retry {
        /// How long to wait until the next attempt, after one that took
        /// `took` in all and was usable for `connected_for` of that. The
        /// delay counts from the start of the attempt, so a slow failure does
        /// not add to the time until the network is tried again.
        pub fn next(&mut self, took: Duration, connected_for: Duration) -> Duration {
            if connected_for >= STABLE_AFTER {
                self.attempt = 0;
            }
            let wait = delay(self.attempt).saturating_sub(took);
            self.attempt = self.attempt.saturating_add(1);
            wait
        }
    }

    /// Why a connection could not be made or ended.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Failure {
        /// Network trouble, a closed channel, or anything not listed below.
        Disconnected,
        AuthFailed,
        HostKeyMismatch,
        VersionMismatch,
        /// The host app is missing or older than the first version with a
        /// session service.
        HostTooOld,
    }

    impl Failure {
        /// Whether trying again can help without the user changing something.
        pub fn should_retry(self) -> bool {
            matches!(self, Failure::Disconnected)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::{encode_frame, peek_hello_version, write_magic_for, FrameReader, Message, ProtoError};

    fn session(id: u64, state: SessionState) -> SessionInfo {
        SessionInfo {
            id,
            kind: SessionKind::Claude,
            cwd: "/Users/me/项目".into(),
            claude_session_id: Some("6f1c0c1e-0000-4000-8000-000000000001".into()),
            title: "修一个问题".into(),
            created_at: 1_700_000_000,
            last_active_at: 1_700_000_100,
            state,
            cols: 120,
            rows: 40,
        }
    }

    fn every_message() -> Vec<TermMessage> {
        let history = HistoryItem {
            claude_session_id: "abc".into(),
            cwd: "/tmp".into(),
            title: "hi".into(),
            updated_at: 5,
            active_session: Some(3),
        };
        let process = ExternalProcess { pid: 77, started_at: 1_700_000_000 };
        let external = ExternalSession {
            process,
            claude_session_id: "abc".into(),
            title: "修一个问题".into(),
            cwd: "/tmp".into(),
            app: "cli".into(),
            status: ExternalStatus::Waiting,
            active_session: Some(1),
            take_over_blocked: Some("不能继续".into()),
        };
        let item = ProgressItem { at: 1_700_000_001, kind: ProgressKind::Tool, text: "Bash: ls".into() };
        let ack =
            TermHelloAck { proto_version: 1, host_version: "0.4.0".into(), home_dir: "/Users/me".into(), user: "me".into() };
        vec![
            TermMessage::Hello(TermHello::new("mac", ClientKind::Cli)),
            TermMessage::HelloAck(ack),
            TermMessage::ListSessions,
            TermMessage::Sessions(vec![
                session(1, SessionState::Running),
                session(2, SessionState::Exited { code: -1 }),
                session(3, SessionState::Lost),
            ]),
            TermMessage::ListHistory,
            TermMessage::History(vec![history]),
            TermMessage::ListDirs { path: Some("/Users/me".into()) },
            TermMessage::Dirs { recent: vec!["/a".into()], path: None, entries: vec!["b".into()] },
            TermMessage::Create { kind: SessionKind::Shell, cwd: "/tmp".into(), resume: None, cols: 80, rows: 24 },
            TermMessage::Created(session(4, SessionState::Running)),
            TermMessage::Attach { id: 1, cols: 80, rows: 24 },
            TermMessage::Detach { id: 1 },
            TermMessage::Input { id: 1, data: b"\x1b[A".to_vec() },
            TermMessage::Resize { id: 1, cols: 50, rows: 20 },
            TermMessage::Restart { id: 2 },
            TermMessage::Close { id: 2 },
            TermMessage::Output { id: 1, data: vec![0, 255, 27] },
            TermMessage::Snapshot { id: 1, data: vec![7; 100_000] },
            TermMessage::SessionChanged(session(1, SessionState::Running)),
            TermMessage::Removed { id: 9 },
            TermMessage::Ping { seq: 1 },
            TermMessage::Pong { seq: 1 },
            TermMessage::Error { code: ErrorCode::BadDirectory, message: "没有这个目录".into() },
            TermMessage::WatchExternal,
            TermMessage::OpenProgress { process },
            TermMessage::CloseProgress,
            TermMessage::TakeOver { claude_session_id: "abc".into(), process, cols: 80, rows: 24 },
            TermMessage::ExternalSessions(vec![external]),
            TermMessage::Progress { process, reset: true, state: ProgressState::Live, items: vec![item] },
            TermMessage::TakeOverFailed { claude_session_id: "abc".into(), message: "还没有退出".into() },
        ]
    }

    #[test]
    fn every_message_round_trips_after_magic() {
        let msgs = every_message();
        let mut bytes = b"Last login: today\n".to_vec();
        write_magic_for::<TermMessage, _>(&mut bytes).unwrap();
        msgs.iter().for_each(|m| bytes.extend(encode_frame(m).unwrap()));
        let mut reader = FrameReader::<_, TermMessage>::for_messages(Cursor::new(bytes));
        assert_eq!(reader.find_magic().unwrap(), 18);
        let got: Vec<TermMessage> = std::iter::from_fn(|| reader.read_message().unwrap()).collect();
        assert_eq!(got, msgs);
    }

    /// Variants may only be appended, so each keeps its number.
    #[test]
    fn variant_numbers_are_fixed() {
        for (index, msg) in every_message().iter().enumerate() {
            assert_eq!(usize::from(encode_frame(msg).unwrap()[4]), index, "{msg:?}");
        }
    }

    #[test]
    fn hello_version_is_readable_by_any_version() {
        let hello = TermHello { proto_version: 9, ..TermHello::new("x", ClientKind::Ios) };
        let frame = encode_frame(&TermMessage::Hello(hello)).unwrap();
        assert_eq!(peek_hello_version(&frame[4..]), Some(9));

        let mut newer = frame[4..].to_vec();
        newer.push(1);
        let mut bytes = (newer.len() as u32).to_be_bytes().to_vec();
        bytes.extend(newer);
        let mut reader = FrameReader::<_, TermMessage>::for_messages(Cursor::new(bytes)).with_version_probe();
        assert_eq!(reader.read_message().unwrap(), Some(TermMessage::placeholder_hello(9)));
    }

    #[test]
    fn connecting_to_the_other_channel_is_an_error() {
        let mut desktop = b"banner\n".to_vec();
        write_magic_for::<Message, _>(&mut desktop).unwrap();
        let mut reader = FrameReader::<_, TermMessage>::for_messages(Cursor::new(desktop));
        assert!(matches!(reader.find_magic(), Err(ProtoError::WrongChannel)));

        let mut reader = FrameReader::new(Cursor::new(TERM_MAGIC.to_vec()));
        assert!(matches!(reader.find_magic(), Err(ProtoError::WrongChannel)));
    }

    #[test]
    fn reconnect_delays_grow_to_a_cap() {
        let secs: Vec<u64> = (0..8).map(|n| reconnect::delay(n).as_secs()).collect();
        assert_eq!(secs, [0, 1, 2, 4, 8, 15, 15, 15]);
        assert_eq!(reconnect::delay(u32::MAX).as_secs(), 15);
    }

    #[test]
    fn retry_delay_starts_over_after_a_stable_connection() {
        let secs = Duration::from_secs;
        let mut retry = reconnect::Retry::default();
        let waits: Vec<Duration> = (0..4).map(|_| retry.next(secs(1), secs(0))).collect();
        assert_eq!(waits, [secs(0), secs(0), secs(1), secs(3)]);
        assert_eq!(retry.next(secs(4), secs(4)), secs(4), "too short to count as stable");
        assert_eq!(retry.next(secs(6), secs(5)), secs(0));
        assert_eq!(retry.next(secs(0), secs(0)), secs(1));
    }

    #[test]
    fn only_disconnects_are_retried() {
        use reconnect::Failure::*;
        assert!(Disconnected.should_retry());
        for failure in [AuthFailed, HostKeyMismatch, VersionMismatch, HostTooOld] {
            assert!(!failure.should_retry(), "{failure:?}");
        }
    }
}
