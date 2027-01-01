//! Against a real host: `SSHR_TEST_SSH_TARGET=me@localhost cargo test -p
//! sshr-client live -- --ignored`. The host needs the session service, and
//! ssh has to log in without asking. Only sessions started here are touched.

use std::process::Command;
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver};
use sshr_proto::term::{ClientKind, TermHello};

use super::*;
use crate::term::conn::TermClient;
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
        let (tx, events) = unbounded();
        let sink = Box::new(move |event| drop(tx.send(event)));
        let client = TermClient::start(connector(&target, None, Default::default()), TermHello::new("test", ClientKind::Desktop), sink);
        let mut live = Live { window: Window::open(), client, events };
        live.wait("connected", WAIT, |ui| ui.connected());
        Some(live)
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
