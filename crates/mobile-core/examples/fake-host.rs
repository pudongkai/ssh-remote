//! A host for the user interface tests of the phone apps: an SSH server on
//! this computer that only shows invented sessions. Prints its port, then
//! runs until its input ends.
//!
//! Typed text appears in the terminal. The line `offline` breaks the
//! connection and keeps it broken for `OFFLINE`.

#[path = "../tests/common/mod.rs"]
mod common;

use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use common::host::{session, Fake, Host, Mode};
use sshr_mobile_core::{HistoryItem, SessionInfo, SessionKind, SessionState};
use sshr_proto::term::SNAPSHOT_RESET;
use sshr_proto::TermMessage;

const OFFLINE: Duration = Duration::from_secs(8);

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
    vec![item("a", "整理测试的历史", Some(1)), item("b", "修复登录页", None)]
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

fn answer(host: &Host, request: &TermMessage, offline: &Mutex<Sender<()>>) -> Option<Vec<TermMessage>> {
    Some(match request {
        TermMessage::Attach { id, cols, rows } => {
            let mut answers = resize(host, *id, *cols, *rows);
            answers.push(TermMessage::Snapshot { id: *id, data: screen(*id) });
            answers
        }
        TermMessage::Resize { id, cols, rows } => resize(host, *id, *cols, *rows),
        TermMessage::Input { id, data } => {
            if String::from_utf8_lossy(data).contains("offline") {
                offline.lock().unwrap().send(()).unwrap();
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
        TermMessage::ListHistory => vec![TermMessage::History(history())],
        _ => return None,
    })
}

fn main() {
    let (offline, went_offline) = channel();
    let offline = Mutex::new(offline);
    let fake = Fake::with_script(Mode::Service, Box::new(move |host, request| answer(host, request, &offline)));
    *fake.host.sessions.lock().unwrap() = sessions();
    println!("{}", fake.proxy.port);
    thread::spawn(|| {
        std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
        std::process::exit(0);
    });
    while went_offline.recv().is_ok() {
        // The echo arrives first.
        thread::sleep(Duration::from_millis(500));
        fake.proxy.freeze_new(true);
        fake.proxy.cut();
        thread::sleep(OFFLINE);
        fake.proxy.freeze_new(false);
        fake.proxy.cut();
    }
}
