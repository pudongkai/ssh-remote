//! A host for the user interface tests of the phone apps: an SSH server on
//! this computer that only shows invented sessions. Prints its port, then
//! runs until its input ends.
//!
//! Typed text appears in the terminal. The line `offline` breaks the
//! connection and keeps it broken for `OFFLINE`.
//!
//! Of the sessions that run elsewhere, one can be continued and goes on
//! while it is watched; one refuses to end; the others can only be watched.

#[path = "../tests/common/mod.rs"]
mod common;

use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use common::host::{session, Fake, Host, Mode};
use common::Proxy;
use sshr_mobile_core::{
    ExternalProcess, ExternalSession, ExternalStatus, HistoryItem, ProgressItem, ProgressKind, ProgressState, SessionInfo,
    SessionKind, SessionState,
};
use sshr_proto::term::{TermHelloAck, SNAPSHOT_RESET};
use sshr_proto::TermMessage;

const OFFLINE: Duration = Duration::from_secs(8);

/// Time the process that is continued takes to end.
const ENDING: Duration = Duration::from_secs(5);

/// Time between two entries of a conversation that goes on.
const PACE: Duration = Duration::from_secs(1);

/// Claude session and pid of the process that can be continued.
const WILLING: (&str, u32) = ("c", 101);

/// The same for one that does not end.
const STUBBORN: (&str, u32) = ("d", 102);

fn sessions() -> Vec<SessionInfo> {
    let claude = SessionInfo {
        kind: SessionKind::Claude,
        cwd: "/Users/me/demo".into(),
        title: "整理测试".into(),
        ..session(1, SessionState::Running)
    };
    let finished = SessionInfo { title: "编译".into(), ..session(2, SessionState::Exited { code: 0 }) };
    vec![claude, finished]
}

fn history() -> Vec<HistoryItem> {
    let item = |id: &str, title: &str, active_session| HistoryItem {
        claude_session_id: id.into(),
        cwd: "/Users/me/demo".into(),
        title: title.into(),
        updated_at: 1_700_000_000,
        active_session,
    };
    vec![item("a", "整理测试的历史", Some(1)), item("b", "修复登录页", None), item("c", "重构解析器的历史", None)]
}

fn external() -> Vec<ExternalSession> {
    let item = |(id, pid): (&str, u32), title: &str, app: &str, status, blocked: Option<&str>| ExternalSession {
        process: ExternalProcess { pid, started_at: 1_700_000_000 },
        claude_session_id: id.into(),
        title: title.into(),
        cwd: "/Users/me/demo".into(),
        app: app.into(),
        status,
        active_session: None,
        take_over_blocked: blocked.map(String::from),
    };
    let twice = Some("同一会话有 2 个进程在运行，请先退出多余的");
    vec![
        item(WILLING, "重构解析器", "cli", ExternalStatus::Busy, None),
        item(STUBBORN, "不肯退出", "cli", ExternalStatus::Idle, None),
        item(("e", 103), "整理依赖", "t3-code", ExternalStatus::Unknown, Some("由 t3-code 启动，只能查看")),
        item(("f", 104), "两处打开", "cli", ExternalStatus::Waiting, twice),
        item(("f", 105), "两处打开", "cli", ExternalStatus::Idle, twice),
    ]
}

fn entry(kind: ProgressKind, text: impl Into<String>) -> ProgressItem {
    ProgressItem { at: 1_700_000_000, kind, text: text.into() }
}

/// What a conversation has to show when it is opened.
fn conversation() -> Vec<ProgressItem> {
    let rounds = (1..=10).flat_map(|n| {
        [
            entry(ProgressKind::User, format!("第 {n} 个问题：解析器哪里可以简化？")),
            entry(ProgressKind::Tool, format!("Read: src/parser_{n}.rs")),
            entry(ProgressKind::Assistant, format!("第 {n} 次回答：可以先把词法分析拆出来。\n\n- 再合并重复的分支\n- 最后补上测试")),
        ]
    });
    let end = [
        entry(ProgressKind::ToolError, "Bash: exit code 1"),
        entry(ProgressKind::Notice, "对话已压缩"),
        entry(ProgressKind::Assistant, "对话的最后一段"),
    ];
    rounds.chain(end).collect()
}

/// Sessions that run elsewhere, and who looks at them.
struct Elsewhere {
    sessions: Mutex<Vec<ExternalSession>>,
    watched: Mutex<Option<ExternalProcess>>,
}

impl Elsewhere {
    fn list(&self) -> TermMessage {
        TermMessage::ExternalSessions(self.sessions.lock().unwrap().clone())
    }

    fn open(&self, process: ExternalProcess) -> TermMessage {
        *self.watched.lock().unwrap() = Some(process);
        let running = self.sessions.lock().unwrap().iter().any(|s| s.process == process);
        let (state, items) = match process.pid {
            _ if !running => (ProgressState::Ended, Vec::new()),
            105 => (ProgressState::NoRecord, Vec::new()),
            _ => (ProgressState::Live, conversation()),
        };
        TermMessage::Progress { process, reset: running, state, items }
    }

    /// Ends the process of this Claude session and continues it, or not.
    fn take_over(&self, host: &Host, claude_session_id: &str) {
        thread::sleep(ENDING);
        if claude_session_id != WILLING.0 {
            let message = "原来的 claude 还没有退出，没有继续；它稍后可能自己退出，退出后可以从历史会话里恢复".into();
            return host.push(&TermMessage::TakeOverFailed { claude_session_id: claude_session_id.into(), message });
        }
        self.sessions.lock().unwrap().retain(|s| s.claude_session_id != claude_session_id);
        host.push(&self.list());
        if let Some(process) = self.watched.lock().unwrap().take() {
            host.push(&TermMessage::Progress { process, reset: false, state: ProgressState::Ended, items: Vec::new() });
        }
        let info = {
            let mut sessions = host.sessions.lock().unwrap();
            let id = sessions.iter().map(|s| s.id + 1).fold(7, u64::max);
            sessions.push(SessionInfo {
                kind: SessionKind::Claude,
                cwd: "/Users/me/demo".into(),
                title: "重构解析器".into(),
                claude_session_id: Some(claude_session_id.into()),
                ..session(id, SessionState::Running)
            });
            sessions.last().unwrap().clone()
        };
        let snapshot = TermMessage::Snapshot { id: info.id, data: screen(info.id) };
        for news in [TermMessage::SessionChanged(info.clone()), TermMessage::Created(info), snapshot] {
            host.push(&news);
        }
    }

    /// The process that does not end is busy from time to time.
    fn change_status(&self) {
        for session in self.sessions.lock().unwrap().iter_mut().filter(|s| s.process.pid == STUBBORN.1) {
            session.status = match session.status {
                ExternalStatus::Idle => ExternalStatus::Busy,
                _ => ExternalStatus::Idle,
            };
        }
    }

    /// Lets the conversation of the process that can be continued go on.
    fn go_on(&self, host: &Host) {
        for n in 1..=u32::MAX {
            thread::sleep(PACE);
            if n % 5 == 0 {
                self.change_status();
                host.push(&self.list());
            }
            let watched = self.watched.lock().unwrap().filter(|process| process.pid == WILLING.1);
            let Some(process) = watched else { continue };
            let items = vec![entry(ProgressKind::Assistant, format!("新进展 {n}"))];
            host.push(&TermMessage::Progress { process, reset: false, state: ProgressState::Live, items });
        }
    }
}

/// A session with history whose program takes pasted text.
fn screen(id: u64) -> Vec<u8> {
    let lines: String = (1..=100).map(|n| format!("第 {n} 行\r\n")).collect();
    format!("{SNAPSHOT_RESET}\x1b[?2004h{lines}会话 {id} 就绪\r\n> ").into_bytes()
}

/// What typing shows: control characters as `^`, so that tests can see them.
fn echo(data: &[u8]) -> Vec<u8> {
    let typed = String::from_utf8_lossy(data).replace("\x1b[200~", "").replace("\x1b[201~", "");
    typed.replace('\x1b', "^").replace('\r', "\r\n> ").into_bytes()
}

/// Gives the session this size and returns the news about it.
fn resize(host: &Host, id: u64, cols: u16, rows: u16) -> Vec<TermMessage> {
    let mut sessions = host.sessions.lock().unwrap();
    let found = sessions.iter_mut().find(|s| s.id == id && s.state == SessionState::Running);
    found
        .map(|s| {
            (s.cols, s.rows) = (cols, rows);
            TermMessage::SessionChanged(s.clone())
        })
        .into_iter()
        .collect()
}

/// What the phone asked for that is not answered at once.
enum Task {
    Offline,
    TakeOver { claude_session_id: String },
}

fn answer(
    host: &Host,
    request: &TermMessage,
    elsewhere: &Elsewhere,
    tasks: &Mutex<Sender<Task>>,
) -> Option<Vec<TermMessage>> {
    Some(match request {
        TermMessage::WatchExternal => vec![elsewhere.list()],
        TermMessage::OpenProgress { process } => vec![elsewhere.open(*process)],
        TermMessage::CloseProgress => {
            *elsewhere.watched.lock().unwrap() = None;
            Vec::new()
        }
        TermMessage::TakeOver { claude_session_id, .. } => {
            tasks.lock().unwrap().send(Task::TakeOver { claude_session_id: claude_session_id.clone() }).unwrap();
            Vec::new()
        }
        TermMessage::Attach { id, cols, rows } => {
            let mut answers = resize(host, *id, *cols, *rows);
            answers.push(TermMessage::Snapshot { id: *id, data: screen(*id) });
            answers
        }
        TermMessage::Resize { id, cols, rows } => resize(host, *id, *cols, *rows),
        TermMessage::Input { id, data } => {
            if String::from_utf8_lossy(data).contains("offline") {
                tasks.lock().unwrap().send(Task::Offline).unwrap();
            }
            vec![TermMessage::Output { id: *id, data: echo(data) }]
        }
        TermMessage::Restart { id } => {
            let mut sessions = host.sessions.lock().unwrap();
            let session = sessions.iter_mut().find(|s| s.id == *id)?;
            session.state = SessionState::Running;
            let snapshot = TermMessage::Snapshot { id: *id, data: screen(*id) };
            vec![TermMessage::SessionChanged(session.clone()), TermMessage::Created(session.clone()), snapshot]
        }
        TermMessage::Close { id } => {
            // Once the continued session is closed, tests can start over.
            let mut sessions = host.sessions.lock().unwrap();
            sessions.iter().find(|s| s.id == *id && s.claude_session_id.as_deref() == Some(WILLING.0))?;
            sessions.retain(|s| s.id != *id);
            *elsewhere.sessions.lock().unwrap() = external();
            vec![TermMessage::Removed { id: *id }, elsewhere.list()]
        }
        TermMessage::ListHistory => vec![TermMessage::History(history())],
        _ => return None,
    })
}

fn main() {
    let (tasks, requested) = channel();
    let tasks = Mutex::new(tasks);
    let elsewhere = Arc::new(Elsewhere { sessions: Mutex::new(external()), watched: Mutex::default() });
    let watched = elsewhere.clone();
    let script = move |host: &Host, request: &TermMessage| answer(host, request, &watched, &tasks);
    let fake = Fake::with_script(Mode::Service, Box::new(script));
    *fake.host.version.lock().unwrap() = TermHelloAck::tagged_version("9.9");
    *fake.host.sessions.lock().unwrap() = sessions();
    println!("{}", fake.proxy.port);
    thread::spawn(|| {
        std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
        std::process::exit(0);
    });
    let (host, progress) = (fake.host.clone(), elsewhere.clone());
    thread::spawn(move || progress.go_on(&host));
    for task in requested {
        match task {
            Task::Offline => go_offline(&fake.proxy),
            Task::TakeOver { claude_session_id } => elsewhere.take_over(&fake.host, &claude_session_id),
        }
    }
}

fn go_offline(proxy: &Proxy) {
    // The echo arrives first.
    thread::sleep(Duration::from_millis(500));
    proxy.freeze_new(true);
    proxy.cut();
    thread::sleep(OFFLINE);
    proxy.freeze_new(false);
    proxy.cut();
}
