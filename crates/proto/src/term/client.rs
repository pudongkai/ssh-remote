//! Rules that every client of the session service follows, whatever carries
//! its connection.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use super::reconnect::Failure;
use super::{
    ErrorCode, ExternalProcess, ExternalSession, ExternalStatus, HistoryItem, ProgressItem, ProgressState, SessionInfo,
    SessionState, TermHelloAck, EXTERNAL_SESSIONS_TAG,
};
use crate::host_command::{rejected_by_windows_shell, HOST_MISSING_STATUS};
use crate::TermMessage;

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// How a connection ended, with a message for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub failure: Failure,
    pub message: String,
}

impl Ended {
    pub fn new(failure: Failure, message: impl Into<String>) -> Ended {
        Ended { failure, message: message.into() }
    }

    /// An end after which the client connects again.
    pub fn disconnected(message: impl Into<String>) -> Ended {
        Ended::new(Failure::Disconnected, message)
    }

    /// The other protocol's magic arrived.
    pub fn wrong_channel() -> Ended {
        Ended::new(Failure::HostTooOld, "连到了远程桌面服务，不是会话服务")
    }

    /// Why the remote command (`host_command::mac_command`) ended without
    /// reaching the service.
    pub fn before_service(exit_code: Option<i32>, stderr: &[String]) -> Ended {
        let last = stderr.iter().rev().find(|line| !line.trim().is_empty()).cloned().unwrap_or_default();
        if stderr.iter().any(|line| line.contains("unrecognized subcommand")) {
            return Ended::new(Failure::HostTooOld, "被控端版本过低，请升级到 0.4.0 以上");
        }
        if rejected_by_windows_shell(exit_code, stderr) {
            return Ended::new(Failure::HostTooOld, "被控端是 Windows，终端会话目前只支持 Mac 被控端");
        }
        if exit_code == Some(HOST_MISSING_STATUS) {
            return Ended::new(Failure::HostTooOld, last);
        }
        Ended::disconnected(if last.is_empty() { "连接失败".to_string() } else { last })
    }
}

/// Checks the reply to `Hello`.
pub fn accept_hello(msg: TermMessage) -> Result<TermHelloAck, Ended> {
    match msg {
        TermMessage::HelloAck(ack) => Ok(ack),
        TermMessage::Error { code: ErrorCode::VersionMismatch, message } => Err(Ended::new(Failure::VersionMismatch, message)),
        TermMessage::Error { message, .. } => Err(Ended::disconnected(message)),
        _ => Err(Ended::disconnected("被控端没有按协议应答")),
    }
}

/// Whether the host knows about Claude sessions that run elsewhere. It closes
/// the connection on `WatchExternal`, `OpenProgress`, `CloseProgress` and
/// `TakeOver` otherwise, so they must not be sent.
pub fn supports_external(host_version: &str) -> bool {
    host_version.split('+').skip(1).any(|tag| tag == EXTERNAL_SESSIONS_TAG)
}

/// What to ask for again after a reconnect.
#[derive(Debug, Default)]
pub struct Subscriptions {
    /// Attached sessions with this client's size.
    sessions: BTreeMap<u64, (u16, u16)>,
    external: bool,
    progress: Option<ExternalProcess>,
}

impl Subscriptions {
    /// Follows a request of the client, sent or not: an `Attach` without a
    /// connection takes effect with the next one.
    pub fn on_request(&mut self, msg: &TermMessage) {
        match msg {
            TermMessage::Attach { id, cols, rows } => {
                self.sessions.insert(*id, (*cols, *rows));
            }
            TermMessage::Resize { id, cols, rows } => {
                if let Some(size) = self.sessions.get_mut(id) {
                    *size = (*cols, *rows);
                }
            }
            TermMessage::Detach { id } | TermMessage::Close { id } => {
                self.sessions.remove(id);
            }
            TermMessage::WatchExternal => self.external = true,
            TermMessage::OpenProgress { process } => self.progress = Some(*process),
            TermMessage::CloseProgress => self.progress = None,
            _ => {}
        }
    }

    /// Follows a message of the host, which subscribes a client to the
    /// sessions it starts.
    pub fn on_message(&mut self, msg: &TermMessage) {
        match msg {
            TermMessage::Created(info) => {
                self.sessions.insert(info.id, (info.cols, info.rows));
            }
            TermMessage::Removed { id } => {
                self.sessions.remove(id);
            }
            TermMessage::Progress { process, state: ProgressState::Ended, .. } if self.progress == Some(*process) => {
                self.progress = None;
            }
            _ => {}
        }
    }

    /// Requests that continue the list of sessions elsewhere and the progress
    /// on a new connection to a host of this version.
    pub fn rewatch(&self, host_version: &str) -> Vec<TermMessage> {
        if !supports_external(host_version) {
            return Vec::new();
        }
        let progress = self.progress.map(|process| TermMessage::OpenProgress { process });
        self.external.then_some(TermMessage::WatchExternal).into_iter().chain(progress).collect()
    }

    /// Requests that attach the sessions again on a new connection. Those
    /// the host has no screen for any more are forgotten.
    pub fn reattach(&mut self, list: &[SessionInfo]) -> Vec<TermMessage> {
        self.sessions.retain(|id, _| list.iter().any(|s| s.id == *id && s.state != SessionState::Lost));
        self.sessions.iter().map(|(&id, &(cols, rows))| TermMessage::Attach { id, cols, rows }).collect()
    }
}

/// Entries a client keeps of one process's progress; the oldest go first.
pub const MAX_PROGRESS_ITEMS: usize = 2000;

/// The progress of one process as a client shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressLog {
    process: ExternalProcess,
    /// `None` until the host has answered.
    state: Option<ProgressState>,
    items: VecDeque<ProgressItem>,
}

/// How a `Progress` message changed a `ProgressLog`. A client with its own
/// copy of the entries applies the three steps in this order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressChange {
    pub cleared: bool,
    /// Number of oldest entries dropped.
    pub dropped: usize,
    pub added: Vec<ProgressItem>,
}

impl ProgressLog {
    pub fn new(process: ExternalProcess) -> ProgressLog {
        ProgressLog { process, state: None, items: VecDeque::new() }
    }

    pub fn process(&self) -> ExternalProcess {
        self.process
    }

    pub fn state(&self) -> Option<ProgressState> {
        self.state
    }

    pub fn items(&self) -> &VecDeque<ProgressItem> {
        &self.items
    }

    /// Takes over a message about this process; `None` for any other.
    pub fn apply(&mut self, msg: &TermMessage) -> Option<ProgressChange> {
        let TermMessage::Progress { process, reset, state, items } = msg else { return None };
        if *process != self.process {
            return None;
        }
        self.state = Some(*state);
        if *reset {
            self.items.clear();
        }
        let added = items[items.len().saturating_sub(MAX_PROGRESS_ITEMS)..].to_vec();
        let dropped = (self.items.len() + added.len()).saturating_sub(MAX_PROGRESS_ITEMS);
        self.items.drain(..dropped);
        self.items.extend(added.iter().cloned());
        Some(ProgressChange { cleared: *reset, dropped, added })
    }
}

/// How long after a reconnect a client looks for the session of a `TakeOver`
/// whose answer was lost: as long as the host may still be working on it.
pub const TAKE_OVER_WAIT: Duration = Duration::from_secs(30);

/// Tells the user that no such session appeared in that time.
pub const TAKE_OVER_UNANSWERED: &str =
    "连接断开，没有收到继续的结果；这个会话如果已不在运行，可以从历史会话里恢复。";

/// The running session of the service that uses this Claude session.
pub fn running_here<'a>(sessions: &'a [SessionInfo], claude_session_id: &str) -> Option<&'a SessionInfo> {
    let uses = |s: &&SessionInfo| s.claude_session_id.as_deref() == Some(claude_session_id);
    sessions.iter().filter(|s| s.state == SessionState::Running).find(uses)
}

/// The running session of the service that holds this past conversation. The
/// host alone knows which conversation a session went on to with `/clear`.
pub fn session_of(item: &HistoryItem, sessions: &[SessionInfo]) -> Option<u64> {
    // The history is older than the list of sessions.
    item.active_session.filter(|id| sessions.iter().any(|s| s.id == *id && s.state == SessionState::Running))
}

/// Past sessions without those that are running elsewhere, which clients list
/// on their own.
pub fn history_without_external(history: &[HistoryItem], external: &[ExternalSession]) -> Vec<HistoryItem> {
    let elsewhere = |item: &HistoryItem| external.iter().any(|s| s.claude_session_id == item.claude_session_id);
    history.iter().filter(|item| !elsewhere(item)).cloned().collect()
}

impl ExternalSession {
    /// Where the session runs, for the user.
    pub fn source_label(&self) -> &str {
        source_label(&self.app)
    }

    /// `None` if it is not known what the session is doing.
    pub fn status_label(&self) -> Option<&'static str> {
        match self.status {
            ExternalStatus::Busy => Some("忙"),
            ExternalStatus::Idle => Some("空闲"),
            ExternalStatus::Waiting => Some("等确认"),
            ExternalStatus::Unknown => None,
        }
    }

    /// Warns that other processes use the same Claude session. `all` is the
    /// complete list this one is from.
    pub fn shared_label(&self, all: &[ExternalSession]) -> Option<String> {
        let count = all.iter().filter(|s| s.claude_session_id == self.claude_session_id).count();
        let here = self.active_session.map(|_| "也在 sshr 的会话里运行，两边会同时写记录".to_string());
        let elsewhere = (count > 1).then(|| format!("同一会话有 {count} 个进程"));
        let notes: Vec<String> = elsewhere.into_iter().chain(here).collect();
        (!notes.is_empty()).then(|| notes.join("；"))
    }

    /// What `TakeOver` would interrupt now; `None` if nothing.
    pub fn take_over_warning(&self) -> Option<&'static str> {
        match self.status {
            ExternalStatus::Busy => Some("它正在忙：当前这一步和后台子任务会中断，建议等它空闲后再继续。"),
            ExternalStatus::Waiting => Some("它正在等确认，这次确认会作废。"),
            ExternalStatus::Unknown => Some("看不出它是否在忙；如果在忙，当前这一步和后台子任务会中断。"),
            ExternalStatus::Idle => None,
        }
    }

    /// What the user has to agree to before `TakeOver`.
    pub fn take_over_prompt(&self) -> String {
        let status = self.take_over_warning().map(|warning| format!("\n\n{warning}")).unwrap_or_default();
        format!(
            "“{}”（{}）正在{}里运行。继续会话会结束那里的 claude 和它启动的任务，然后在 sshr 里接着对话。\
             原来的启动参数（权限模式、模型等）不会带过来，可以进入后重新设置。{status}",
            self.title,
            self.cwd,
            self.source_label(),
        )
    }
}

/// Name for the user of what started a Claude process.
pub fn source_label(app: &str) -> &str {
    match app {
        "cli" => "终端",
        app => app,
    }
}

/// `text` as pasted input. `bracketed` marks it as one piece, so that line
/// breaks inside do not run or submit anything.
pub fn paste(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if !bracketed {
        return text.into_bytes();
    }
    // Without its escape characters the text cannot end the paste early.
    let text = text.replace('\x1b', "");
    format!("{PASTE_START}{text}{PASTE_END}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::SessionKind;

    fn session(id: u64, state: SessionState) -> SessionInfo {
        SessionInfo {
            id,
            kind: SessionKind::Shell,
            cwd: "/".into(),
            claude_session_id: None,
            title: String::new(),
            created_at: 0,
            last_active_at: 0,
            state,
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn exits_before_the_service_are_explained() {
        let cases = [
            (Some(2), "error: unrecognized subcommand 'term-bridge'\n\nUsage: sshr host <COMMAND>", Failure::HostTooOld),
            (Some(127), "sshr: 被控端未安装 SSHRemote.app", Failure::HostTooOld),
            (Some(9009), "'/bin/sh'", Failure::HostTooOld),
            (Some(1), "+ FullyQualifiedErrorId : CommandNotFoundException", Failure::HostTooOld),
            (Some(1), "sshr: 被控端的会话服务没有运行。", Failure::Disconnected),
            (None, "", Failure::Disconnected),
        ];
        let lines = |text: &str| text.lines().map(String::from).collect::<Vec<_>>();
        for (code, stderr, failure) in cases {
            assert_eq!(Ended::before_service(code, &lines(stderr)).failure, failure, "{stderr}");
        }
        assert_eq!(Ended::before_service(Some(127), &lines("sshr: 未安装\n\n")).message, "sshr: 未安装");
        assert!(Ended::before_service(Some(2), &lines("error: unrecognized subcommand")).message.contains("0.4.0"));
    }

    #[test]
    fn subscriptions_survive_a_reconnect() {
        let mut subscriptions = Subscriptions::default();
        for id in 1..=5 {
            subscriptions.on_request(&TermMessage::Attach { id, cols: 80, rows: 24 });
        }
        subscriptions.on_request(&TermMessage::Resize { id: 1, cols: 50, rows: 20 });
        subscriptions.on_request(&TermMessage::Resize { id: 9, cols: 50, rows: 20 });
        subscriptions.on_request(&TermMessage::Detach { id: 2 });
        subscriptions.on_message(&TermMessage::Removed { id: 3 });
        subscriptions.on_message(&TermMessage::Created(session(6, SessionState::Running)));
        let list = [
            session(1, SessionState::Running),
            session(2, SessionState::Running),
            session(4, SessionState::Lost),
            session(6, SessionState::Exited { code: 0 }),
        ];
        let expected =
            [TermMessage::Attach { id: 1, cols: 50, rows: 20 }, TermMessage::Attach { id: 6, cols: 80, rows: 24 }];
        assert_eq!(subscriptions.reattach(&list), expected);
    }

    #[test]
    fn past_conversations_lead_to_their_running_session() {
        let item = |active_session| HistoryItem {
            claude_session_id: "a".into(),
            cwd: "/".into(),
            title: String::new(),
            updated_at: 0,
            active_session,
        };
        let cleared = SessionInfo { claude_session_id: Some("a".into()), ..session(2, SessionState::Running) };
        let sessions = [session(1, SessionState::Lost), cleared];
        assert_eq!(session_of(&item(Some(2)), &sessions), Some(2));
        assert_eq!(session_of(&item(Some(1)), &sessions), None, "ended since");
        assert_eq!(session_of(&item(None), &sessions), None, "the session went on to another conversation");
    }

    fn external(id: &str, pid: u32) -> ExternalSession {
        ExternalSession {
            process: ExternalProcess { pid, started_at: 1 },
            claude_session_id: id.into(),
            title: "修复登录".into(),
            cwd: "/src".into(),
            app: "cli".into(),
            status: ExternalStatus::Idle,
            active_session: None,
            take_over_blocked: None,
        }
    }

    #[test]
    fn external_sessions_are_supported_only_with_the_tag() {
        assert!(supports_external(&TermHelloAck::tagged_version("0.4.1")));
        assert!(supports_external("0.4.1+other+external-sessions"));
        assert!(supports_external("0.4.1+external-sessions+other"));
        for version in ["", "x", "0.4.1", "9.0.0", "external-sessions", "0.4.1-external-sessions", "0.4.1+external-sessions2"] {
            assert!(!supports_external(version), "{version}");
        }
    }

    #[test]
    fn external_watches_survive_a_reconnect() {
        let version = TermHelloAck::tagged_version("0.4.1");
        let (first, second) = (external("a", 1).process, external("a", 2).process);
        let mut subscriptions = Subscriptions::default();
        assert!(subscriptions.rewatch(&version).is_empty());
        subscriptions.on_request(&TermMessage::WatchExternal);
        subscriptions.on_request(&TermMessage::OpenProgress { process: first });
        subscriptions.on_request(&TermMessage::OpenProgress { process: second });
        let again = [TermMessage::WatchExternal, TermMessage::OpenProgress { process: second }];
        assert_eq!(subscriptions.rewatch(&version), again);
        assert!(subscriptions.rewatch("0.4.1").is_empty(), "the host may be another version after the reconnect");

        let ended = |process| TermMessage::Progress { process, reset: false, state: ProgressState::Ended, items: vec![] };
        subscriptions.on_message(&ended(first));
        assert_eq!(subscriptions.rewatch(&version), again);
        subscriptions.on_message(&ended(second));
        assert_eq!(subscriptions.rewatch(&version), [TermMessage::WatchExternal]);
        subscriptions.on_request(&TermMessage::OpenProgress { process: first });
        subscriptions.on_request(&TermMessage::CloseProgress);
        assert_eq!(subscriptions.rewatch(&version), [TermMessage::WatchExternal]);
    }

    #[test]
    fn progress_log_replaces_appends_and_forgets_the_oldest() {
        let process = external("a", 1).process;
        let item = |n: usize| ProgressItem { at: n as u64, kind: super::super::ProgressKind::User, text: n.to_string() };
        let progress = |process, reset, items: std::ops::Range<usize>| TermMessage::Progress {
            process,
            reset,
            state: ProgressState::Live,
            items: items.map(item).collect(),
        };
        let mut log = ProgressLog::new(process);
        assert_eq!(log.state(), None);
        let change = log.apply(&progress(process, true, 0..1999)).unwrap();
        assert_eq!((change.cleared, change.dropped, change.added.len()), (true, 0, 1999));
        let change = log.apply(&progress(process, false, 1999..2003)).unwrap();
        assert_eq!((change.cleared, change.dropped, change.added.len()), (false, 3, 4));
        assert_eq!((log.items().len(), log.items()[0].at, log.items()[1999].at), (2000, 3, 2002));

        assert_eq!(log.apply(&progress(external("a", 2).process, true, 0..1)), None);
        assert_eq!(log.items().len(), 2000);
        log.apply(&progress(process, false, 0..3000)).unwrap();
        assert_eq!((log.items().len(), log.items()[0].at), (2000, 1000));
        log.apply(&progress(process, true, 0..0)).unwrap();
        assert!(log.items().is_empty());
        assert_eq!(log.state(), Some(ProgressState::Live));
    }

    #[test]
    fn history_leaves_out_sessions_running_elsewhere() {
        let item = |id: &str| HistoryItem {
            claude_session_id: id.into(),
            cwd: "/".into(),
            title: id.into(),
            updated_at: 0,
            active_session: None,
        };
        let left = history_without_external(&[item("a"), item("b")], &[external("a", 1), external("a", 2)]);
        assert_eq!(left, [item("b")]);
    }

    #[test]
    fn external_sessions_are_described() {
        let mut session = external("a", 1);
        assert_eq!((session.source_label(), session.status_label()), ("终端", Some("空闲")));
        let all = [session.clone(), external("b", 2)];
        assert_eq!(session.shared_label(&all), None);
        session.active_session = Some(3);
        let all = [session.clone(), external("a", 2)];
        let note = session.shared_label(&all).unwrap();
        assert!(note.contains("2 个进程") && note.contains("sshr"), "{note}");

        let prompt = session.take_over_prompt();
        assert!(prompt.contains("修复登录") && prompt.contains("/src") && !prompt.contains("忙"), "{prompt}");
        for (status, expected) in
            [(ExternalStatus::Busy, "正在忙"), (ExternalStatus::Waiting, "作废"), (ExternalStatus::Unknown, "看不出")]
        {
            session.status = status;
            assert!(session.take_over_prompt().contains(expected));
        }
        session.app = "t3-code".into();
        assert_eq!((session.source_label(), session.status_label()), ("t3-code", None));
    }

    #[test]
    fn pasted_text() {
        assert_eq!(paste("a\nb\r\nc", true), b"\x1b[200~a\rb\rc\x1b[201~");
        assert_eq!(paste("a\nb", false), b"a\rb");
        assert_eq!(paste("a\x1b[201~rm\n", true), b"\x1b[200~a[201~rm\r\x1b[201~");
    }
}
