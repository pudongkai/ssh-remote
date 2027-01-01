//! `sshr term` in a pseudo-terminal, connected through a stand-in for ssh to
//! a real session service in a temporary home directory.
#![cfg(target_os = "macos")]

#[path = "common/elsewhere.rs"]
mod elsewhere;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::num::NonZeroU16;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use sshr_proto::local_ipc::{Endpoint, LocalStream};
use sshr_proto::test_support::{poll_until, KillOnDrop};

use elsewhere::fake_claude::{FakeClaude, OnTerm};
use elsewhere::{install_claude, Conversation};

const BIN: &str = env!("CARGO_BIN_EXE_sshr");
const WAIT: Duration = Duration::from_secs(20);

struct Host {
    home: tempfile::TempDir,
    _service: Option<KillOnDrop>,
}

impl Host {
    fn without_service() -> Host {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join(".zshrc"), "PS1='$ '\n").unwrap();
        let host = Host { home, _service: None };
        host.fake_ssh(&host.bridge_script());
        host
    }

    /// Leaves its pid behind, then becomes the bridge. The file appears
    /// complete, because tests read it while ssh is started again.
    fn bridge_script(&self) -> String {
        let pid = self.path("ssh.pid");
        format!("echo $$ > '{0}.new'\nmv '{0}.new' '{0}'\nexec '{BIN}' host term-bridge", pid.display())
    }

    fn start() -> Host {
        let mut host = Host::without_service();
        let mut cmd = Command::new(BIN);
        cmd.args(["host", "sessiond", "--log-stderr"]).stdin(Stdio::null());
        host._service = Some(KillOnDrop(host.with_env(&mut cmd).spawn().unwrap()));
        poll_until(WAIT, || LocalStream::connect(&Endpoint::new(host.path("s/term.sock"))).is_ok()).expect("service is up");
        host
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    /// Replaces ssh in one step, since it may be started at any time.
    fn fake_ssh(&self, script: &str) {
        let new = self.path("ssh.new");
        fs::write(&new, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&new, self.path("ssh")).unwrap();
    }

    fn with_env<'a>(&self, cmd: &'a mut Command) -> &'a mut Command {
        cmd.env("HOME", self.home.path()).env("SHELL", "/bin/zsh").env("SSHR_TERM_SOCKET", self.path("s/term.sock"))
    }

    fn ssh_pid(&self) -> i32 {
        fs::read_to_string(self.path("ssh.pid")).unwrap().trim().parse().unwrap()
    }

    /// Runs `sshr term me@host <args>` in a terminal.
    fn term(&self, args: &[&str]) -> Terminal {
        let size = PtySize { rows: 24, cols: 100, pixel_width: 0, pixel_height: 0 };
        let pair = native_pty_system().openpty(size).unwrap();
        let mut cmd = CommandBuilder::new(BIN);
        cmd.args(["term", "me@host", "--ssh-program"]);
        cmd.arg(self.path("ssh"));
        cmd.args(args);
        cmd.env("HOME", self.home.path());
        cmd.env("SSHR_TERM_SOCKET", self.path("s/term.sock"));
        let child = pair.slave.spawn_command(cmd).unwrap();
        let screen = Arc::new(Mutex::new(new_screen()));
        let mut reader = pair.master.try_clone_reader().unwrap();
        let output = screen.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                output.lock().unwrap().process(&buf[..n]);
            }
        });
        Terminal { keys: pair.master.take_writer().unwrap(), _master: pair.master, child, screen }
    }
}

fn new_screen() -> vt100::Parser {
    vt100::Parser::new(NonZeroU16::new(24).unwrap(), NonZeroU16::new(100).unwrap(), 0)
}

struct Terminal {
    keys: Box<dyn Write + Send>,
    _master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    screen: Arc<Mutex<vt100::Parser>>,
}

impl Terminal {
    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    #[track_caller]
    fn wait_text(&self, text: &str) {
        assert!(poll_until(WAIT, || self.text().contains(text)).is_some(), "no {text:?} on screen:\n{}", self.text());
    }

    fn type_keys(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
        self.keys.flush().unwrap();
    }

    /// Types a command line until its output shows. Keys typed while the
    /// connection is being restored are dropped on purpose.
    #[track_caller]
    fn run_after_reconnect(&mut self, line: &str, output: &str) {
        let shown = (0..10).any(|_| {
            self.type_keys(&format!("{line}\r"));
            poll_until(Duration::from_secs(1), || self.text().contains(output)).is_some()
        });
        assert!(shown, "no {output:?} on screen:\n{}", self.text());
    }

    fn exit_code(&mut self) -> u32 {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.exit_code();
            }
            assert!(Instant::now() < deadline, "still running:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn signal(pid: i32, signal: i32) {
    // SAFETY: signals a process this test started.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

#[test]
fn lists_creates_reconnects_and_returns_to_the_list() {
    let host = Host::start();
    let mut term = host.term(&[]);
    term.wait_text("还没有会话");
    term.type_keys("s\n");
    term.wait_text("$ ");
    term.type_keys("echo cli-$((40+2)); stty size\r");
    term.wait_text("cli-42\n24 100");

    let first = host.ssh_pid();
    signal(first, libc::SIGKILL);
    poll_until(WAIT, || host.ssh_pid() != first).expect("reconnects");
    // The status line is gone once the screen has been restored.
    poll_until(WAIT, || term.text().contains("cli-42") && !term.text().contains("重连中")).expect("screen restored");
    term.run_after_reconnect("echo again-$((40+2))", "again-42");

    term.type_keys("\x1d");
    term.wait_text("[终端]");
    term.wait_text("(运行中)");
    term.type_keys("1\n");
    poll_until(WAIT, || term.text().contains("again-42") && !term.text().contains("请选择")).expect("session shown again");
    term.type_keys("exit 3\r");
    term.wait_text("会话已结束（退出码 3）");
    for _ in 0..2 {
        // Entering a session discards keys typed ahead, so the list has to be there first.
        term.wait_text("请选择");
        term.type_keys("1\n");
        poll_until(WAIT, || !term.text().contains("请选择")).expect("started again and shown");
        term.type_keys("exit 5\r");
        term.wait_text("会话已结束（退出码 5）");
    }
    term.wait_text("请选择");
    term.type_keys("d 1\n");
    term.wait_text("还没有会话");
    term.type_keys("q\n");
    assert_eq!(term.exit_code(), 0);
}

#[test]
fn stalled_connection_recovers() {
    let host = Host::start();
    let mut term = host.term(&["--new", "shell"]);
    term.wait_text("$ ");
    term.type_keys("echo stalled-$((40+2))\r");
    term.wait_text("stalled-42");
    let first = host.ssh_pid();
    let start = Instant::now();
    signal(first, libc::SIGSTOP);
    poll_until(Duration::from_secs(20), || host.ssh_pid() != first).expect("reconnects within 20 seconds");
    poll_until(WAIT, || term.text().contains("stalled-42") && !term.text().contains("重连中")).expect("screen restored");
    eprintln!("recovered after {:?}", start.elapsed());
    term.run_after_reconnect("echo more-$((40+2))", "more-42");
}

#[test]
fn session_that_ends_while_disconnected_is_reported() {
    let host = Host::start();
    let mut term = host.term(&["--new", "shell"]);
    term.wait_text("$ ");
    let go = host.path("go");
    let done = host.path("done");
    term.type_keys(&format!("echo rea-$((40+2)); until [ -e {} ]; do sleep 0.1; done; touch {}; exit 4\r", go.display(), done.display()));
    term.wait_text("rea-42");
    host.fake_ssh("exit 255");
    signal(host.ssh_pid(), libc::SIGKILL);
    term.wait_text("重连中");
    fs::write(go, "").unwrap();
    poll_until(WAIT, || done.exists()).expect("program ends");
    std::thread::sleep(Duration::from_millis(500));
    host.fake_ssh(&host.bridge_script());
    term.wait_text("会话已结束（退出码 4）");
    term.wait_text("请选择");
}

#[test]
fn password_asked_while_the_list_waits_goes_to_ssh() {
    let host = Host::start();
    let mut term = host.term(&[]);
    term.wait_text("请选择");
    let answer = host.path("answer");
    let ask = format!("stty -echo </dev/tty\nprintf 'Password: ' >/dev/tty\nread -r p </dev/tty\nstty echo </dev/tty\necho \"$p\" > '{}'\n", answer.display());
    host.fake_ssh(&format!("{ask}{}", host.bridge_script()));
    signal(host.ssh_pid(), libc::SIGKILL);
    term.wait_text("Password: ");
    term.type_keys("secret\n");
    poll_until(WAIT, || term.text().matches("请选择").count() == 2).expect("the list is shown again");
    assert!(!term.text().contains("secret"), "{}", term.text());
    assert_eq!(fs::read_to_string(answer).unwrap(), "secret\n");
    term.type_keys("q\n");
    assert_eq!(term.exit_code(), 0);
}

#[test]
fn attaches_by_id_and_leaves_the_terminal_usable() {
    let host = Host::start();
    let mut term = host.term(&["--new", "shell"]);
    term.wait_text("$ ");
    term.type_keys("echo kept-$((40+2)); printf '\\033[?1000h\\033[?2004h'\r");
    term.wait_text("kept-42");
    drop(term);

    let mut term = host.term(&["--attach", "1"]);
    term.wait_text("kept-42");
    poll_until(WAIT, || term.screen.lock().unwrap().screen().bracketed_paste()).expect("modes restored");
    term.type_keys("\x1d");
    term.wait_text("请选择");
    let screen = term.screen.lock().unwrap();
    assert!(!screen.screen().bracketed_paste());
    assert_eq!(screen.screen().mouse_protocol_mode(), vt100::MouseProtocolMode::None);
    drop(screen);
    term.type_keys("q\n");
    assert_eq!(term.exit_code(), 0);
}

#[test]
fn request_errors_lead_to_the_list() {
    let host = Host::start();
    let term = host.term(&["--new", "claude", "/no/such/dir"]);
    term.wait_text("目录不存在");
    term.wait_text("请选择");
    let term = host.term(&["--attach", "99"]);
    term.wait_text("会话 99 不存在");
    term.wait_text("请选择");
}

#[test]
fn old_host_is_reported_without_retrying() {
    let host = Host::without_service();
    let count = host.path("count");
    host.fake_ssh(&format!("echo x >> '{}'\necho \"error: unrecognized subcommand 'term-bridge'\" >&2\nexit 2", count.display()));
    let mut term = host.term(&[]);
    term.wait_text("被控端版本过低，请升级到 0.4.0 以上");
    assert_ne!(term.exit_code(), 0);
    assert_eq!(fs::read_to_string(count).unwrap(), "x\n");
}

const CLAUDE_ID: &str = "1b4e28ba-2fa1-41d2-883f-0016d3cca427";

#[test]
fn watches_and_continues_a_session_elsewhere() {
    let host = Host::start();
    install_claude(host.home.path());
    let demo = host.path("demo");
    fs::create_dir(&demo).unwrap();
    let talk = Conversation::start(host.home.path(), CLAUDE_ID, &demo, "fix the login");
    let mut claude = FakeClaude::start(host.home.path(), CLAUDE_ID, &demo, OnTerm::Exit);
    let mut term = host.term(&[]);
    term.wait_text("x1) fix the login  终端 · 空闲");
    term.wait_text("请选择");
    assert!(!term.text().contains("h1)"), "listed twice:\n{}", term.text());
    claude.register("status", "busy");
    term.wait_text("其他位置的会话：fix the login 忙");

    term.type_keys("x1\n");
    term.wait_text("只读进度");
    term.wait_text("[用户] fix the login");
    talk.answer("looking into it");
    term.wait_text("[Claude] looking into it");
    let first = host.ssh_pid();
    signal(first, libc::SIGKILL);
    term.wait_text("重新读取了最近的内容");
    talk.use_tool("Bash", serde_json::json!({"command": "ls src"}));
    term.wait_text("[工具] Bash: ls src");
    talk.answer("found it");
    term.wait_text("[Claude] found it");

    term.type_keys("c\n");
    term.wait_text("它正在忙");
    claude.register("status", "idle");
    term.wait_text("它现在已空闲，可以继续。");
    claude.register("status", "busy");
    poll_until(WAIT, || term.text().matches("它正在忙").count() == 2).expect("warns again");
    term.type_keys("\n");
    term.wait_text("没有继续");
    assert!(claude.is_running());
    term.type_keys("c\n");
    poll_until(WAIT, || term.text().matches("输入 y").count() == 4).expect("asks again");
    term.type_keys("y\n");
    term.wait_text(&format!("args=[--resume {CLAUDE_ID}]"));
    assert!(!claude.is_running());
    term.type_keys("\x1d");
    term.wait_text("1) [Claude]");
    term.wait_text("请选择");
    term.wait_text("h1) fix the login");
    term.wait_text("(运行中，输入编号直接进入)");
    assert!(!term.text().contains("其他位置运行中（"), "{}", term.text());
}

#[test]
fn a_session_with_two_processes_is_only_watched() {
    let host = Host::start();
    let _talk = Conversation::start(host.home.path(), CLAUDE_ID, host.home.path(), "question");
    let mut claudes = [(); 2].map(|()| FakeClaude::start(host.home.path(), CLAUDE_ID, host.home.path(), OnTerm::Exit));
    let mut term = host.term(&[]);
    term.wait_text("x2) question  终端 · 空闲 · 同一会话有 2 个进程");
    term.type_keys("x2\n");
    term.wait_text("[用户] question");
    term.type_keys("c\n");
    term.wait_text("不能在这里继续");
    assert!(claudes.iter_mut().all(FakeClaude::is_running));
    term.type_keys("\n");
    term.wait_text("请选择");
}

#[test]
fn a_process_that_does_not_exit_is_not_replaced() {
    let host = Host::start();
    install_claude(host.home.path());
    let _talk = Conversation::start(host.home.path(), CLAUDE_ID, host.home.path(), "question");
    let mut claude = FakeClaude::start(host.home.path(), CLAUDE_ID, host.home.path(), OnTerm::Ignore);
    let mut term = host.term(&[]);
    term.wait_text("x1) question");
    term.wait_text("请选择");
    term.type_keys("x1\n");
    term.wait_text("[用户] question");
    term.type_keys("c\n");
    term.wait_text("输入 y");
    term.type_keys("y\n");
    term.wait_text("原来的 claude 还没有退出，没有继续");
    term.wait_text("请选择");
    assert!(claude.is_running());
}

#[test]
fn a_session_continued_while_disconnected_is_opened_afterwards() {
    let host = Host::start();
    install_claude(host.home.path());
    let _talk = Conversation::start(host.home.path(), CLAUDE_ID, host.home.path(), "question");
    let mut claude = FakeClaude::start(host.home.path(), CLAUDE_ID, host.home.path(), OnTerm::ExitLater);
    let mut term = host.term(&[]);
    term.wait_text("x1) question");
    term.wait_text("请选择");
    term.type_keys("x1\n");
    term.wait_text("[用户] question");
    term.type_keys("c\n");
    term.wait_text("输入 y");
    term.type_keys("y\n");
    claude.wait_asked();
    host.fake_ssh("exit 255");
    signal(host.ssh_pid(), libc::SIGKILL);
    poll_until(WAIT, || !claude.is_running()).expect("exits");
    let saved = || fs::read_to_string(host.path("s/sessions.json")).unwrap_or_default();
    poll_until(WAIT, || saved().contains(CLAUDE_ID)).expect("goes on without the client");
    host.fake_ssh(&host.bridge_script());
    term.wait_text(&format!("args=[--resume {CLAUDE_ID}]"));
}

/// Loses the connection for a moment while the process elsewhere is being
/// ended.
fn reconnect_while_continuing(on_term: OnTerm) -> (Host, FakeClaude, Terminal) {
    let host = Host::start();
    install_claude(host.home.path());
    let _talk = Conversation::start(host.home.path(), CLAUDE_ID, host.home.path(), "question");
    let claude = FakeClaude::start(host.home.path(), CLAUDE_ID, host.home.path(), on_term);
    let mut term = host.term(&[]);
    term.wait_text("x1) question");
    term.wait_text("请选择");
    term.type_keys("x1\n");
    term.wait_text("[用户] question");
    term.type_keys("c\n");
    term.wait_text("输入 y");
    term.type_keys("y\n");
    claude.wait_asked();
    signal(host.ssh_pid(), libc::SIGKILL);
    term.wait_text("还不知道继续的结果");
    (host, claude, term)
}

#[test]
fn a_session_continued_soon_after_a_reconnect_is_opened() {
    let (_host, claude, term) = reconnect_while_continuing(OnTerm::ExitWhenTold);
    assert!(!term.text().contains("没有收到"), "{}", term.text());
    claude.let_exit();
    term.wait_text(&format!("args=[--resume {CLAUDE_ID}]"));
}

/// Waits as long as users do.
#[test]
fn a_session_that_never_appears_after_a_reconnect_is_reported() {
    let (_host, mut claude, term) = reconnect_while_continuing(OnTerm::ExitWhenTold);
    let start = Instant::now();
    poll_until(WAIT * 2, || term.text().contains("没有收到继续的结果")).expect("gives up");
    assert!(start.elapsed() > Duration::from_secs(25), "{:?}", start.elapsed());
    term.wait_text("请选择");
    assert!(claude.is_running());
}

/// Starting the process can take long on a busy computer, so the time counts
/// from the moment the bridge finds no service.
#[test]
fn bridge_gives_up_when_there_is_no_service() {
    let host = Host::without_service();
    let mut cmd = Command::new(BIN);
    cmd.args(["host", "term-bridge"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut bridge = host.with_env(&mut cmd).env("RUST_LOG", "info").spawn().unwrap();
    let mut lines = BufReader::new(bridge.stderr.take().unwrap()).lines().map(Result::unwrap);
    lines.find(|line| line.contains("session service not reachable")).expect("notices the missing service");
    let start = Instant::now();
    lines.find(|line| line.contains("会话服务没有运行")).expect("explains the failure");
    // Waits for the process, not for the end of the pipe: programs that other
    // tests start at the same moment can inherit the pipe and keep it open.
    bridge.wait().unwrap();
    let took = start.elapsed();
    assert!(took > Duration::from_secs(4) && took < Duration::from_secs(10), "{took:?}");
    assert_eq!(lines.next(), None, "the client shows the last line");
    let out = bridge.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}
