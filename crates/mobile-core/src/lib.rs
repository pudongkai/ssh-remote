//! Terminal sessions of a Mac for the iOS and Android apps: logs in over SSH,
//! speaks the session protocol and reconnects by itself. The apps draw the
//! terminal; screen contents are passed on unchanged.
//!
//! No call here blocks. Everything the host reports arrives at the
//! `Listener`, on a background thread.

mod client;
mod keys;
mod logging;
mod reconnect;
mod ssh;

use std::sync::{Arc, LazyLock};

pub use keys::{generate_ed25519, KeyPair};
pub use logging::{init_logging, LogSink};
pub use sshr_proto::term::reconnect::Failure;
pub use sshr_proto::term::{
    ErrorCode, ExternalProcess, ExternalSession, ExternalStatus, HistoryItem, ProgressItem, ProgressKind, ProgressState,
    SessionInfo, SessionKind, SessionState,
};
use sshr_proto::TermMessage;
use tokio::runtime::Runtime;

use client::{Shared, TakeOver};

uniffi::setup_scaffolding!();

/// Runs the connections of all clients.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("sshr-core")
        .enable_all()
        .build()
        .expect("start the connection threads")
});

#[derive(Clone, uniffi::Enum)]
pub enum Auth {
    /// As created by `generate_ed25519`.
    Key { private_key_pem: String },
    Password { password: String },
}

#[derive(Clone, uniffi::Record)]
pub struct Config {
    /// Name or address.
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: Auth,
    /// The fingerprint the user confirmed earlier; `None` for a new host.
    pub host_key: Option<String>,
    /// Name of this device for the host's log.
    pub device_name: String,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum ClientError {
    #[error("密钥无法使用：{reason}")]
    InvalidKey { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ConnectionState {
    Connecting,
    Connected { host_version: String, home_dir: String, user: String },
    /// The connection is gone or could not be made; another attempt follows
    /// by itself.
    Reconnecting { reason: String },
    /// Trying again would not help. Nothing happens until `Client::connect`.
    Failed { failure: Failure, reason: String },
}

/// Submitted text that may not have reached its session.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct UnsentText {
    pub id: u64,
    pub text: String,
}

/// A Claude session that runs elsewhere on the host, with the texts that
/// describe it to the user.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExternalInfo {
    pub session: ExternalSession,
    /// Where it runs.
    pub source: String,
    /// `None` if it is not known what it is doing.
    pub status: Option<String>,
    /// Warning that other processes use the same Claude session.
    pub shared: Option<String>,
    /// What the user has to agree to before `Client::take_over`.
    pub take_over_prompt: String,
}

/// News about the process given to `Client::open_progress`. They apply to the
/// entries on screen in the order of the fields.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ProgressUpdate {
    pub process: ExternalProcess,
    pub state: ProgressState,
    pub cleared: bool,
    /// Number of oldest entries to remove.
    pub dropped: u32,
    pub added: Vec<ProgressItem>,
}

/// Receives what happens on a connection, one call at a time. A slow call
/// delays the ones after it; the host then skips ahead to a new snapshot.
/// Implementations may call the `Client`, and must not throw.
#[uniffi::export(with_foreign)]
pub trait Listener: Send + Sync {
    fn on_state(&self, state: ConnectionState);
    /// The complete list, after every change.
    fn on_sessions(&self, sessions: Vec<SessionInfo>);
    /// Past sessions except those that run elsewhere; also after a change of
    /// `on_external` that affects them.
    fn on_history(&self, items: Vec<HistoryItem>);
    /// Claude sessions that run elsewhere on the host, one entry for each
    /// process: the complete list, after every change. Stays empty if the
    /// host does not know about them.
    fn on_external(&self, sessions: Vec<ExternalInfo>);
    fn on_progress(&self, update: ProgressUpdate);
    /// `Client::take_over` did not work, or its result was lost with the
    /// connection and no session appeared within half a minute after the
    /// reconnect. Success is reported by `on_opened`.
    fn on_take_over_failed(&self, claude_session_id: String, message: String);
    /// `entries` are names of the subdirectories of `path`.
    fn on_dirs(&self, recent: Vec<String>, path: Option<String>, entries: Vec<String>);
    /// A session started by `create`, `restart` or `take_over`; its snapshot
    /// follows. It may have another size than this device, which
    /// `Client::resize` changes.
    fn on_opened(&self, session: SessionInfo);
    /// Replaces everything the terminal showed before.
    fn on_snapshot(&self, id: u64, data: Vec<u8>);
    fn on_output(&self, id: u64, data: Vec<u8>);
    /// Text given to `Client::submit` that belongs back in the input box:
    /// its session ended before it was sent, or, with `maybe_sent`, the
    /// connection was lost before its arrival was confirmed. The next
    /// snapshot shows whether it arrived; it is not sent again by itself.
    fn on_unsent(&self, id: u64, text: String, maybe_sent: bool);
    /// The host refused a request.
    fn on_error(&self, code: ErrorCode, message: String);
    /// Asks the user about a host seen for the first time; may block until
    /// they answered. After `true` the app stores the fingerprint and passes
    /// it as `Config::host_key` from then on.
    fn on_host_key(&self, fingerprint: String) -> bool;
}

/// The terminal sessions of one host.
///
/// Requests return whether they were sent, which needs a connection.
#[derive(uniffi::Object)]
pub struct Client {
    shared: Arc<Shared>,
}

#[uniffi::export]
impl Client {
    /// Does not connect yet.
    #[uniffi::constructor]
    pub fn new(config: Config, listener: Arc<dyn Listener>) -> Result<Arc<Client>, ClientError> {
        Ok(Arc::new(Client { shared: Shared::new(config, listener)? }))
    }

    /// Connects and stays connected until `disconnect`. Does nothing if that
    /// is already under way.
    pub fn connect(&self) {
        self.shared.start(RUNTIME.handle());
    }

    /// Ends the connection; the sessions keep running on the host. Attached
    /// sessions are attached again after the next `connect`. A listener call
    /// in progress may still finish. Returns submitted text that would
    /// otherwise have come back through `Listener::on_unsent`: whose arrival
    /// was not confirmed, or whose session has ended.
    pub fn disconnect(&self) -> Vec<UnsentText> {
        self.shared.stop()
    }

    /// To be called when the network changed or the app came to the
    /// foreground: finds out quickly whether the connection still works, and
    /// connects at once instead of waiting for the next attempt.
    pub fn network_changed(&self) {
        self.shared.network_changed();
    }

    /// Answered by `Listener::on_history`.
    pub fn list_history(&self) -> bool {
        self.shared.request(TermMessage::ListHistory)
    }

    /// Answered by `Listener::on_dirs`. Without `path` only the recent
    /// project directories are returned.
    pub fn list_dirs(&self, path: Option<String>) -> bool {
        self.shared.request(TermMessage::ListDirs { path })
    }

    /// Starts a session and attaches to it. `resume` is the Claude session to
    /// continue.
    pub fn create(&self, kind: SessionKind, cwd: String, resume: Option<String>, cols: u16, rows: u16) -> bool {
        self.shared.request(TermMessage::Create { kind, cwd, resume, cols, rows })
    }

    /// Follows a session: a snapshot, then its output. Without a connection
    /// this happens as soon as there is one.
    pub fn attach(&self, id: u64, cols: u16, rows: u16) -> bool {
        self.shared.request(TermMessage::Attach { id, cols, rows })
    }

    /// Stops following a session. Returns submitted text that was still
    /// waiting for the session; it belongs back in the input box and is not
    /// sent any more.
    pub fn detach(&self, id: u64) -> Vec<String> {
        self.shared.detach(id)
    }

    /// Keys typed into the terminal of an attached session. They are dropped
    /// unless its current screen is known, so that a pile of keys is not
    /// executed blindly after a reconnect.
    pub fn input(&self, id: u64, data: Vec<u8>) -> bool {
        self.shared.input(id, &data)
    }

    /// Sends text from the input box as one paste, then Enter. While the
    /// session is not reachable the text waits for its next snapshot.
    /// `bracketed` tells whether the terminal is in bracketed paste mode.
    /// Returns `false`, having done nothing, if the session is not running.
    pub fn submit(&self, id: u64, text: String, bracketed: bool) -> bool {
        self.shared.submit(id, text, bracketed)
    }

    /// Tells the size of this device's terminal.
    pub fn resize(&self, id: u64, cols: u16, rows: u16) -> bool {
        self.shared.request(TermMessage::Resize { id, cols, rows })
    }

    /// Starts a finished session again and attaches to it.
    pub fn restart(&self, id: u64) -> bool {
        self.shared.request(TermMessage::Restart { id })
    }

    /// Follows what a process of `Listener::on_external` does, instead of the
    /// one followed before. Starts without entries. Without a connection this
    /// happens as soon as there is one.
    pub fn open_progress(&self, process: ExternalProcess) -> bool {
        self.shared.open_progress(process)
    }

    pub fn close_progress(&self) -> bool {
        self.shared.close_progress()
    }

    /// Ends `process`, which the user agreed to, and continues its Claude
    /// session in a session of the host. Takes up to half a minute; answered
    /// by `Listener::on_opened` or `Listener::on_take_over_failed`, also if
    /// the connection is lost meanwhile.
    pub fn take_over(&self, claude_session_id: String, process: ExternalProcess, cols: u16, rows: u16) -> bool {
        self.shared.take_over(TakeOver { claude_session_id, process, cols, rows })
    }

    /// Ends a session and removes it from the list. Not named `close`, which
    /// in Kotlin releases the object.
    pub fn close_session(&self, id: u64) -> bool {
        self.shared.request(TermMessage::Close { id })
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

#[uniffi::remote(Enum)]
pub enum Failure {
    Disconnected,
    AuthFailed,
    HostKeyMismatch,
    VersionMismatch,
    HostTooOld,
}

#[uniffi::remote(Enum)]
pub enum SessionKind {
    Claude,
    Shell,
}

#[uniffi::remote(Enum)]
pub enum SessionState {
    Running,
    Exited { code: i32 },
    Lost,
}

#[uniffi::remote(Enum)]
pub enum ErrorCode {
    VersionMismatch,
    NoSuchSession,
    BadDirectory,
    ClaudeNotFound,
    TooManySessions,
    Io,
    InvalidRequest,
}

#[uniffi::remote(Record)]
pub struct SessionInfo {
    pub id: u64,
    pub kind: SessionKind,
    pub cwd: String,
    pub claude_session_id: Option<String>,
    pub title: String,
    pub created_at: u64,
    pub last_active_at: u64,
    pub state: SessionState,
    pub cols: u16,
    pub rows: u16,
}

#[uniffi::remote(Record)]
pub struct HistoryItem {
    pub claude_session_id: String,
    pub cwd: String,
    pub title: String,
    pub updated_at: u64,
    pub active_session: Option<u64>,
}

#[uniffi::remote(Record)]
pub struct ExternalProcess {
    pub pid: u32,
    pub started_at: u64,
}

#[uniffi::remote(Enum)]
pub enum ExternalStatus {
    Busy,
    Idle,
    Waiting,
    Unknown,
}

#[uniffi::remote(Record)]
pub struct ExternalSession {
    pub process: ExternalProcess,
    pub claude_session_id: String,
    pub title: String,
    pub cwd: String,
    pub app: String,
    pub status: ExternalStatus,
    pub active_session: Option<u64>,
    pub take_over_blocked: Option<String>,
}

#[uniffi::remote(Enum)]
pub enum ProgressKind {
    User,
    Assistant,
    Tool,
    ToolError,
    Notice,
}

#[uniffi::remote(Record)]
pub struct ProgressItem {
    pub at: u64,
    pub kind: ProgressKind,
    pub text: String,
}

#[uniffi::remote(Enum)]
pub enum ProgressState {
    Live,
    NoRecord,
    Unreadable,
    Ended,
}
