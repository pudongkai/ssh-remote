//! Against a real host: `SSHR_TEST_SSH_TARGET=me@localhost cargo test -p
//! sshr-client live -- --ignored`. The host needs the session service, and
//! ssh has to log in without asking. Only sessions started here are touched.
//!
//! The test of sessions elsewhere brings its own service and home directory:
//! `SSHR_TEST_BIN=$PWD/target/debug/sshr cargo test -p sshr-client live --
//! --ignored`.

use std::process::Command;
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver};
use sshr_proto::term::{ClientKind, TermHello};

use super::*;
use crate::term::conn::{Connect, TermClient};
use crate::term::window::connector;

const WAIT: Duration = Duration::from_secs(20);

struct Live {
    window: Window,
    client: TermClient,
    events: Receiver<TermEvent>,
}

impl Live {
    fn connect() -> Option<Live> {
        let target = std::env::var("SSHR_TEST_SSH_TARGET").ok()?;
        Some(Live::with(connector(&target, None, Default::default())))
    }

    fn with(connect: Connect) -> Live {
        let (tx, events) = unbounded();
        let sink = Box::new(move |event| drop(tx.send(event)));
        let client = TermClient::start(connect, TermHello::new("test", ClientKind::Desktop), sink);
        let mut live = Live { window: Window::open(), client, events };
        live.wait("connected", WAIT, |ui| ui.connected());
        live
    }

    fn step(&mut self, input: Vec<Event>) {
        while let Ok(event) = self.events.try_recv() {
            self.window.ui.on_event(event);
        }
        self.window.frame(input);
        for msg in self.window.sent() {
            self.client.send(msg);
        }
    }

    #[track_caller]
    fn wait(&mut self, what: &str, within: Duration, done: impl Fn(&TermUi) -> bool) {
        let deadline = Instant::now() + within;
        while !done(&self.window.ui) {
            assert!(Instant::now() < deadline, "no {what}; screen:\n{}", self.window.text());
            self.step(Vec::new());
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    #[track_caller]
    fn wait_text(&mut self, text: &str) {
        self.wait(text, WAIT, |ui| ui.shown.as_ref().is_some_and(|s| s.live && s.view.text().contains(text)));
    }

    #[cfg(target_os = "macos")]
    #[track_caller]
    fn wait_drawn(&mut self, text: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.window.drawn().contains(text) {
            assert!(Instant::now() < deadline, "no {text:?} in:\n{}", self.window.drawn());
            self.step(Vec::new());
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    #[cfg(target_os = "macos")]
    #[track_caller]
    fn click(&mut self, text: &str) {
        self.window.click(text);
        self.step(Vec::new());
    }

    fn type_line(&mut self, text: &str) {
        self.step(vec![Event::Text(text.into())]);
        self.key(Key::Enter, Modifiers::NONE);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.step(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
    }
}

/// The ssh process this test started.
fn own_ssh() -> String {
    let parent = std::process::id().to_string();
    let found = Command::new("pgrep").args(["-n", "-P", &parent, "ssh"]).output().unwrap();
    String::from_utf8(found.stdout).unwrap().trim().to_string()
}

fn signal(pid: &str, name: &str) {
    assert!(Command::new("kill").args([name, pid]).status().unwrap().success());
}

#[test]
#[ignore = "needs SSHR_TEST_SSH_TARGET"]
fn live_shell_survives_a_dead_and_a_frozen_connection() {
    let Some(mut live) = Live::connect() else { return };
    live.window.ui.create(SessionKind::Shell, "/tmp".into(), None);
    live.wait("session", WAIT, |ui| ui.shown.as_ref().is_some_and(|s| s.live));
    let id = live.window.ui.shown.as_ref().unwrap().id;
    live.step(Vec::new());
    live.type_line("echo sshr-$((40+2))");
    live.wait_text("sshr-42");
    for name in ["-KILL", "-STOP"] {
        let ssh = own_ssh();
        signal(&ssh, name);
        live.wait("disconnect", WAIT, |ui| !ui.connected());
        let start = Instant::now();
        live.wait_text("sshr-42");
        eprintln!("{name}: picture back {:?} after the loss was noticed", start.elapsed());
    }
    live.type_line("echo again-$((1+1))");
    live.wait_text("again-2");
    live.window.ui.send(TermMessage::Close { id });
    live.wait("closed session", WAIT, |ui| ui.shown.is_none());
}

#[cfg(target_os = "macos")]
#[path = "../../../../tests/common/elsewhere.rs"]
mod elsewhere;

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs SSHR_TEST_BIN"]
fn live_session_elsewhere_is_watched_and_continued() {
    use elsewhere::fake_claude::{FakeClaude, OnTerm};
    use sshr_proto::test_support::KillOnDrop;

    use crate::remote::{RemoteProcess, TransportCommand};

    let Ok(bin) = std::env::var("SSHR_TEST_BIN") else { return };
    let id = "1b4e28ba-2fa1-41d2-883f-0016d3cca427";
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("s/term.sock");
    elsewhere::install_claude(home.path());
    let demo = home.path().join("demo");
    std::fs::create_dir(&demo).unwrap();
    let talk = elsewhere::Conversation::start(home.path(), id, &demo, "登录页点提交后没有反应，帮我看看");
    let mut claude = FakeClaude::start(home.path(), id, &demo, OnTerm::Exit);
    let mut service = Command::new(&bin);
    service.args(["host", "sessiond"]).env("HOME", home.path()).env("SHELL", "/bin/zsh").env("SSHR_TERM_SOCKET", &socket);
    let _service = KillOnDrop(service.spawn().unwrap());
    let command = TransportCommand::new(&bin, vec!["host".into(), "term-bridge".into()]);
    let env = [("HOME".to_string(), home.path().into()), ("SSHR_TERM_SOCKET".to_string(), socket.into())];
    let mut live = Live::with(Box::new(move || RemoteProcess::spawn_quiet(&command, &env)));

    live.wait("session elsewhere", WAIT, |ui| !ui.elsewhere.sessions().is_empty());
    live.click("登录页点提交后");
    live.wait_drawn("只读进度");
    live.wait_drawn("没有反应，帮我看看");
    talk.use_tool("Bash", serde_json::json!({"command": "rg -n onSubmit src/login"}));
    talk.answer("找到了：提交按钮的处理函数没有绑定。我来改。");
    live.wait_drawn("处理函数没有绑定");
    live.click("继续会话");
    live.wait_drawn("会结束那里的 claude");
    assert!(claude.is_running());
    live.click("结束那边并继续");
    live.wait_text(&format!("args=[--resume {id}]"));
    assert!(!claude.is_running());
}
