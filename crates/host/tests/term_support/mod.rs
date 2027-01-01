//! A real `sessiond` in a temporary home directory with its own socket and a
//! stand-in for `claude`, and a client for it.
#![allow(dead_code)]

pub mod fake_claude;

use std::fs;
use std::num::NonZeroU16;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sshr_proto::crossbeam_channel::{self, Receiver};
use sshr_proto::local_ipc::{Endpoint, LocalStream};
use sshr_proto::term::client::supports_external;
use sshr_proto::term::{ClientKind, ErrorCode, HistoryItem, SessionInfo, SessionKind, SessionState, TermHello};
use sshr_proto::test_support::{poll_until, KillOnDrop};
use sshr_proto::{spawn_reader, write_frame, FrameReader, TermMessage};

pub const BIN: &str = env!("CARGO_BIN_EXE_sshr-host");
pub const WAIT: Duration = Duration::from_secs(15);

/// Prints how it was started, then waits. With `~/talks` present it records a
/// conversation, with `~/registers` it registers itself as Claude Code does.
/// Leaves a file behind on hangup, after a while if `~/lingers` is present.
pub const FAKE_CLAUDE: &str = r#"#!/bin/sh
[ "$1" = --version ] && exit 0
REGISTRATION="$HOME/.claude/sessions/$$.json"
trap 'touch "$HOME/hangup"; [ -e "$HOME/lingers" ] && sleep 1; rm -f "$REGISTRATION"; exit 0' HUP
if [ -e "$HOME/registers" ]; then
  mkdir -p "$HOME/.claude/sessions"
  printf '{"pid":%s,"sessionId":"%s","cwd":"%s","procStart":"%s","entrypoint":"cli","status":"idle"}' \
    $$ "$2" "$PWD" "$(LC_ALL=C TZ=UTC ps -o lstart= -p $$)" > "$REGISTRATION"
fi
if [ -e "$HOME/talks" ]; then
  mkdir -p "$HOME/.claude/projects/-demo"
  echo "{\"type\":\"user\",\"cwd\":\"$PWD\",\"message\":{\"content\":\"question\"}}" > "$HOME/.claude/projects/-demo/$2.jsonl"
fi
echo "args=[$*] cwd=[$PWD] term=[$TERM]"
while :; do sleep 0.1; done
"#;

pub struct Host {
    pub home: tempfile::TempDir,
    pub process: Option<KillOnDrop>,
}

impl Host {
    pub fn start() -> Host {
        Host::start_with(|_| {})
    }

    pub fn start_with(prepare: impl FnOnce(&Path)) -> Host {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let claude = bin.join("claude");
        fs::write(&claude, FAKE_CLAUDE).unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(home.path().join(".zshrc"), "PATH=\"$HOME/bin:/usr/bin:/bin\"\nPS1='$ '\n").unwrap();
        prepare(home.path());
        let mut host = Host { home, process: None };
        host.launch();
        host
    }

    pub fn launch(&mut self) {
        let child = Command::new(BIN)
            .args(["sessiond", "--log-stderr"])
            .env("HOME", self.home.path())
            .env("SHELL", "/bin/zsh")
            .env("SSHR_TERM_SOCKET", self.socket())
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn sessiond");
        self.process = Some(KillOnDrop(child));
        poll_until(WAIT, || LocalStream::connect(&Endpoint::new(self.socket())).is_ok()).expect("sessiond is up");
    }

    pub fn pid(&self) -> i32 {
        self.process.as_ref().unwrap().0.id() as i32
    }

    pub fn stop(&mut self, signal: i32) {
        // SAFETY: signals the child this test started.
        unsafe { libc::kill(self.pid(), signal) };
        let child = &mut self.process.as_mut().unwrap().0;
        poll_until(WAIT, || child.try_wait().unwrap().is_some()).expect("sessiond exits");
        self.process = None;
    }

    pub fn socket(&self) -> PathBuf {
        self.home.path().join("s/term.sock")
    }

    /// The home directory as shells report it.
    pub fn home(&self) -> String {
        self.home.path().canonicalize().unwrap().to_str().unwrap().to_string()
    }

    pub fn client(&self) -> Client {
        let mut client = self.connect(TermHello::new("test", ClientKind::Cli));
        match client.next() {
            TermMessage::HelloAck(ack) => assert!(supports_external(&ack.host_version), "{}", ack.host_version),
            other => panic!("expected HelloAck, got {other:?}"),
        }
        client
    }

    pub fn connect(&self, hello: TermHello) -> Client {
        let stream = LocalStream::connect(&Endpoint::new(self.socket())).unwrap();
        let mut reader = FrameReader::<_, TermMessage>::for_messages(stream.try_clone().unwrap());
        assert_eq!(reader.find_magic().unwrap(), 0);
        let (tx, incoming) = crossbeam_channel::unbounded();
        spawn_reader(reader, tx);
        let mut client = Client { stream, incoming, raw: Vec::new(), snapshots: 0, screen: parser(80, 24) };
        client.send(TermMessage::Hello(hello));
        client
    }
}

pub fn parser(cols: u16, rows: u16) -> vt100::Parser {
    vt100::Parser::new(NonZeroU16::new(rows).unwrap(), NonZeroU16::new(cols).unwrap(), 5000)
}

pub struct Client {
    pub stream: LocalStream,
    pub incoming: Receiver<TermMessage>,
    /// Last snapshot and the output after it.
    pub raw: Vec<u8>,
    pub snapshots: usize,
    pub screen: vt100::Parser,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.stream.shutdown();
    }
}

impl Client {
    pub fn send(&mut self, msg: TermMessage) {
        write_frame(&mut self.stream, &msg).unwrap();
    }

    pub fn try_next(&mut self, within: Duration) -> Option<TermMessage> {
        let msg = self.incoming.recv_timeout(within).ok()?;
        match &msg {
            TermMessage::Snapshot { data, .. } => {
                self.raw = data.clone();
                self.snapshots += 1;
                self.screen.process(data);
            }
            TermMessage::Output { data, .. } => {
                self.raw.extend_from_slice(data);
                self.screen.process(data);
            }
            _ => {}
        }
        Some(msg)
    }

    pub fn next(&mut self) -> TermMessage {
        self.try_next(WAIT).expect("message from sessiond")
    }

    pub fn wait_for<T>(&mut self, what: &str, mut pick: impl FnMut(&TermMessage) -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if let Some(found) = self.try_next(Duration::from_millis(100)).as_ref().and_then(&mut pick) {
                return found;
            }
        }
        panic!("no {what}; screen:\n{}", self.screen.screen().contents());
    }

    /// Waits until the visible screen contains `text`.
    pub fn wait_text(&mut self, text: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.screen.screen().contents().contains(text) {
            assert!(Instant::now() < deadline, "no {text:?} on screen:\n{}", self.screen.screen().contents());
            self.try_next(Duration::from_millis(100));
        }
    }

    pub fn wait_error(&mut self) -> ErrorCode {
        self.wait_for("error", |msg| match msg {
            TermMessage::Error { code, .. } => Some(*code),
            _ => None,
        })
    }

    pub fn request(&mut self, kind: SessionKind, cwd: &str, resume: Option<String>, cols: u16, rows: u16) {
        self.screen = parser(cols, rows);
        self.send(TermMessage::Create { kind, cwd: cwd.into(), resume, cols, rows });
    }

    pub fn wait_created(&mut self) -> SessionInfo {
        self.wait_for("Created", |msg| match msg {
            TermMessage::Created(info) => Some(info.clone()),
            TermMessage::Error { code, message } => panic!("{code:?}: {message}"),
            _ => None,
        })
    }

    /// Starts a shell and waits for its prompt.
    pub fn shell(&mut self, cwd: &str) -> u64 {
        self.request(SessionKind::Shell, cwd, None, 80, 24);
        let id = self.wait_created().id;
        self.wait_text("$ ");
        id
    }

    pub fn attach(&mut self, id: u64, cols: u16, rows: u16) {
        self.screen = parser(cols, rows);
        let before = self.snapshots;
        self.send(TermMessage::Attach { id, cols, rows });
        while self.snapshots == before {
            self.next();
        }
    }

    pub fn input(&mut self, id: u64, data: &[u8]) {
        self.send(TermMessage::Input { id, data: data.to_vec() });
    }

    /// Types a command line.
    pub fn run(&mut self, id: u64, line: &str) {
        self.input(id, format!("{line}\r").as_bytes());
    }

    /// Pid printed by `STUBBORN`. The typed command line has no number there.
    pub fn child_pid(&mut self) -> i32 {
        let deadline = Instant::now() + WAIT;
        loop {
            let text = self.screen.screen().contents();
            if let Some(pid) = text.split("child=").find_map(|rest| rest.split('=').next()?.parse().ok()) {
                return pid;
            }
            assert!(Instant::now() < deadline, "no pid on screen:\n{text}");
            self.try_next(Duration::from_millis(100));
        }
    }

    pub fn sessions(&mut self) -> Vec<SessionInfo> {
        self.send(TermMessage::ListSessions);
        self.wait_for("Sessions", |msg| match msg {
            TermMessage::Sessions(list) => Some(list.clone()),
            _ => None,
        })
    }

    pub fn state(&mut self, id: u64) -> Option<SessionState> {
        self.sessions().into_iter().find(|s| s.id == id).map(|s| s.state)
    }

    pub fn wait_state(&mut self, id: u64, state: SessionState) {
        self.wait_for("state change", |msg| match msg {
            TermMessage::SessionChanged(info) => (info.id == id && info.state == state).then_some(()),
            _ => None,
        });
    }

    pub fn history(&mut self) -> Vec<HistoryItem> {
        self.send(TermMessage::ListHistory);
        self.wait_for("History", |msg| match msg {
            TermMessage::History(items) => Some(items.clone()),
            _ => None,
        })
    }

    /// Everything received since the last snapshot, history included, one
    /// entry per line, without control sequences.
    pub fn lines(&self) -> Vec<String> {
        let mut out = parser(200, 24);
        let mut lines = Vec::new();
        for line in self.raw.split(|&b| b == b'\n') {
            out.process(b"\x1bc");
            out.process(line);
            lines.push(out.screen().contents().trim().to_string());
        }
        lines
    }

    /// Numbers on lines of the form `n=<number>`.
    pub fn numbers(&self) -> Vec<u32> {
        self.lines().iter().filter_map(|line| line.strip_prefix("n=")?.parse().ok()).collect()
    }
}

pub fn process_exists(pid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence.
    unsafe { libc::kill(pid, 0) == 0 }
}
