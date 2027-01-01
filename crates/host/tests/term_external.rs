//! Claude sessions that run outside the session service: listing, watching
//! and continuing them. The only processes touched are stand-ins started here.
#![cfg(target_os = "macos")]

mod term_support;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;
use sshr_host::install::sessiond::runs_other_build;
use sshr_proto::local_ipc::Endpoint;
use sshr_proto::term::{
    ErrorCode, ExternalProcess, ExternalSession, ExternalStatus, ProgressState, SessionInfo, SessionKind, SessionState,
};
use sshr_proto::test_support::poll_until;
use sshr_proto::TermMessage;
use term_support::fake_claude::{FakeClaude, OnTerm};
use term_support::{parser, Client, Host, BIN, WAIT};

const ID: &str = "11111111-2222-4333-8444-555555555555";
const OTHER_ID: &str = "11111111-2222-4333-8444-666666666666";

/// Changes reach clients within this time.
const SOON: Duration = Duration::from_secs(5);

fn conversation(home: &Path, id: &str) -> PathBuf {
    home.join(format!(".claude/projects/-demo/{id}.jsonl"))
}

fn say(home: &Path, id: &str, text: &str) {
    let path = conversation(home, id);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let line = json!({"type": "user", "cwd": home.join("项目"), "message": {"content": text}});
    writeln!(File::options().create(true).append(true).open(path).unwrap(), "{line}").unwrap();
}

/// A service whose home has the directory `项目`.
fn host() -> Host {
    Host::start_with(|home| fs::create_dir(home.join("项目")).unwrap())
}

/// A stand-in with a conversation, started in `项目`.
fn elsewhere(host: &Host, id: &str, on_term: OnTerm) -> FakeClaude {
    say(host.home.path(), id, "第一个问题");
    FakeClaude::start(host.home.path(), id, &host.home.path().join("项目"), on_term)
}

fn take_over(client: &mut Client, id: &str, process: ExternalProcess) {
    client.screen = parser(200, 24);
    client.send(TermMessage::TakeOver { claude_session_id: id.into(), process, cols: 200, rows: 24 });
}

fn wait_failure(client: &mut Client) -> String {
    client.wait_for("TakeOverFailed", |msg| match msg {
        TermMessage::TakeOverFailed { message, .. } => Some(message.clone()),
        TermMessage::Created(info) => panic!("started {info:?}"),
        _ => None,
    })
}

/// Waits for a list that `wanted` accepts.
fn wait_list(client: &mut Client, wanted: impl Fn(&[ExternalSession]) -> bool) -> Vec<ExternalSession> {
    let asked = Instant::now();
    let list = client.wait_for("list of sessions elsewhere", |msg| match msg {
        TermMessage::ExternalSessions(list) => wanted(list).then(|| list.clone()),
        _ => None,
    });
    assert!(asked.elapsed() < SOON, "{:?}", asked.elapsed());
    list
}

/// The current list.
fn list(client: &mut Client) -> Vec<ExternalSession> {
    client.send(TermMessage::WatchExternal);
    wait_list(client, |_| true)
}

fn wait_progress(client: &mut Client) -> (ExternalProcess, bool, ProgressState, Vec<String>) {
    client.wait_for("Progress", |msg| match msg {
        TermMessage::Progress { process, reset, state, items } => {
            Some((*process, *reset, *state, items.iter().map(|item| item.text.clone()).collect()))
        }
        _ => None,
    })
}

fn running(client: &mut Client) -> Vec<SessionInfo> {
    client.sessions().into_iter().filter(|s| s.state == SessionState::Running).collect()
}

fn resume(client: &mut Client, id: &str) {
    client.request(SessionKind::Claude, "~", Some(id.into()), 200, 24);
}

#[test]
fn list_follows_what_runs_elsewhere() {
    let host = Host::start_with(|home| {
        fs::create_dir(home.join("项目")).unwrap();
        fs::write(home.join("registers"), "").unwrap();
    });
    let mut client = host.client();
    let mut unaware = host.client();
    assert_eq!(list(&mut client), []);
    client.request(SessionKind::Claude, "~", None, 200, 24);
    client.wait_created();
    client.wait_text("args=[--session-id");

    let mut claude = elsewhere(&host, ID, OnTerm::Exit);
    let found = wait_list(&mut client, |list| !list.is_empty());
    let expected = ExternalSession {
        process: claude.process,
        claude_session_id: ID.into(),
        title: "第一个问题".into(),
        cwd: host.home.path().join("项目").to_str().unwrap().into(),
        app: "cli".into(),
        status: ExternalStatus::Idle,
        active_session: None,
        take_over_blocked: None,
    };
    assert_eq!(found, [expected], "without the session started by the service");
    claude.register("status", "busy");
    wait_list(&mut client, |list| list[0].status == ExternalStatus::Busy);
    claude.register("name", "登录问题");
    wait_list(&mut client, |list| list[0].title == "登录问题");
    claude.kill();
    wait_list(&mut client, |list| list.is_empty());

    while let Some(msg) = unaware.try_next(Duration::from_millis(100)) {
        assert!(matches!(msg, TermMessage::SessionChanged(_)), "{msg:?} was sent to a client that did not ask");
    }
}

#[test]
fn progress_follows_the_conversation() {
    let host = host();
    let mut client = host.client();
    let mut claude = elsewhere(&host, ID, OnTerm::Exit);
    let process = claude.process;
    client.send(TermMessage::OpenProgress { process });
    assert_eq!(wait_progress(&mut client), (process, true, ProgressState::Live, vec!["第一个问题".into()]));
    say(host.home.path(), ID, "第二个问题");
    assert_eq!(wait_progress(&mut client), (process, false, ProgressState::Live, vec!["第二个问题".into()]));

    // `/clear` starts another conversation in the same process.
    claude.register("sessionId", OTHER_ID);
    assert_eq!(wait_progress(&mut client), (process, true, ProgressState::NoRecord, vec![]));
    say(host.home.path(), OTHER_ID, "重新开始");
    assert_eq!(wait_progress(&mut client), (process, true, ProgressState::Live, vec!["重新开始".into()]));

    client.send(TermMessage::CloseProgress);
    say(host.home.path(), OTHER_ID, "没有人看");
    assert_eq!(client.try_next(Duration::from_secs(3)), None);

    client.send(TermMessage::OpenProgress { process });
    let before = vec!["重新开始".into(), "没有人看".into()];
    assert_eq!(wait_progress(&mut client), (process, true, ProgressState::Live, before));
    claude.kill();
    assert_eq!(wait_progress(&mut client), (process, false, ProgressState::Ended, vec![]));
    client.send(TermMessage::OpenProgress { process });
    assert_eq!(wait_progress(&mut client), (process, false, ProgressState::Ended, vec![]));
}

#[test]
fn a_session_is_taken_over() {
    let host = host();
    let mut client = host.client();
    let mut claude = elsewhere(&host, ID, OnTerm::Exit);
    assert_eq!(list(&mut client).len(), 1);
    take_over(&mut client, ID, claude.process);
    let info = client.wait_created();
    assert_eq!((info.kind, info.claude_session_id.as_deref()), (SessionKind::Claude, Some(ID)));
    client.wait_text(&format!("args=[--resume {ID}] cwd=["));
    client.wait_text("/项目] term=[xterm-256color]");
    assert!(!claude.is_running());
    assert_eq!(list(&mut client), []);
    assert_eq!(client.history()[0].active_session, Some(info.id));
    client.input(info.id, b"x");
    assert_eq!(running(&mut client).len(), 1);
}

#[test]
fn a_session_without_a_conversation_starts_over() {
    let host = host();
    fs::create_dir_all(host.home.path().join(".claude/projects")).unwrap();
    let claude = FakeClaude::start(host.home.path(), ID, &host.home.path().join("项目"), OnTerm::Exit);
    let mut client = host.client();
    take_over(&mut client, ID, claude.process);
    client.wait_created();
    client.wait_text(&format!("args=[--session-id {ID}]"));
}

#[test]
fn a_process_that_does_not_exit_is_left_alone() {
    let host = host();
    let (mut client, mut other) = (host.client(), host.client());
    let mut claude = elsewhere(&host, ID, OnTerm::Ignore);
    let asked = Instant::now();
    take_over(&mut client, ID, claude.process);
    // The service goes on working, but does not start the session twice.
    client.send(TermMessage::Ping { seq: 9 });
    client.wait_for("Pong", |msg| (*msg == TermMessage::Pong { seq: 9 }).then_some(()));
    take_over(&mut other, ID, claude.process);
    assert!(wait_failure(&mut other).contains("正在被继续"));
    resume(&mut other, ID);
    assert_eq!(other.wait_error(), ErrorCode::InvalidRequest);
    assert!(asked.elapsed() < Duration::from_secs(5), "answered while waiting");

    assert!(wait_failure(&mut client).contains("还没有退出"));
    assert!(asked.elapsed() >= Duration::from_secs(10), "{:?}", asked.elapsed());
    assert!(claude.is_running());
    assert!(client.sessions().is_empty());
}

#[test]
fn nothing_is_ended_if_the_session_cannot_go_on_here() {
    let host = host();
    let mut client = host.client();
    let mut claude = elsewhere(&host, ID, OnTerm::Exit);
    let mut expect_refusal = |claude: &mut FakeClaude, reason: &str| {
        take_over(&mut client, ID, claude.process);
        let message = wait_failure(&mut client);
        assert!(message.contains(reason), "{message}");
        std::thread::sleep(Duration::from_millis(500));
        assert!(claude.is_running(), "{reason}");
    };
    let (project, moved) = (host.home.path().join("项目"), host.home.path().join("moved"));
    fs::rename(&project, &moved).unwrap();
    expect_refusal(&mut claude, "目录不存在");
    fs::rename(&moved, &project).unwrap();

    claude.signal(libc::SIGSTOP);
    poll_until(WAIT, || claude.is_stopped()).expect("stand-in is paused");
    expect_refusal(&mut claude, "暂停");
    claude.signal(libc::SIGCONT);
    poll_until(WAIT, || !claude.is_stopped()).expect("stand-in goes on");

    fs::remove_file(host.home.path().join("bin/claude")).unwrap();
    expect_refusal(&mut claude, "运行不了 claude");
    let rc = host.home.path().join(".zshrc");
    fs::write(&rc, format!("{}alias claude='X=1 claude'\n", fs::read_to_string(&rc).unwrap())).unwrap();
    expect_refusal(&mut claude, "运行不了 claude");
}

#[test]
fn a_change_just_before_the_end_is_noticed() {
    let host = host();
    let mut client = host.client();
    let mut claude = elsewhere(&host, ID, OnTerm::Exit);
    // Looking for `claude` takes until the flag appears.
    let rc = host.home.path().join(".zshrc");
    let slow = "touch ~/looking; while [ ! -e ~/go-on ]; do sleep 0.05; done\n";
    fs::write(&rc, format!("{}{slow}", fs::read_to_string(&rc).unwrap())).unwrap();
    take_over(&mut client, ID, claude.process);
    poll_until(WAIT, || host.home.path().join("looking").exists()).expect("lookup starts");
    claude.register("sessionId", OTHER_ID);
    fs::write(host.home.path().join("go-on"), "").unwrap();
    assert!(wait_failure(&mut client).contains("换了会话"));
    std::thread::sleep(Duration::from_millis(500));
    assert!(claude.is_running());
}

#[test]
fn claude_started_in_a_shell_here_belongs_to_it() {
    let host = Host::start_with(|home| fs::write(home.join("registers"), "").unwrap());
    let mut client = host.client();
    say(host.home.path(), ID, "一");
    say(host.home.path(), OTHER_ID, "二");
    let shell = client.shell("~");
    client.run(shell, &format!("claude x {ID} & claude x {OTHER_ID} &"));
    let registered = || fs::read_dir(host.home.path().join(".claude/sessions")).map_or(0, |dir| dir.count());
    poll_until(WAIT, || registered() == 2).expect("both are registered");
    poll_until(WAIT, || client.history().iter().all(|item| item.active_session == Some(shell))).expect("both belong to the shell");
    assert_eq!(list(&mut client), []);
    for id in [ID, OTHER_ID] {
        resume(&mut client, id);
        assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);
    }
}

#[test]
fn one_of_two_clients_takes_over() {
    let host = host();
    let claude = elsewhere(&host, ID, OnTerm::ExitLater);
    let (mut first, mut second) = (host.client(), host.client());
    take_over(&mut first, ID, claude.process);
    take_over(&mut second, ID, claude.process);
    let outcome = |client: &mut Client| {
        client.wait_for("outcome", |msg| match msg {
            TermMessage::Created(_) => Some(true),
            TermMessage::TakeOverFailed { .. } => Some(false),
            _ => None,
        })
    };
    let outcomes = [outcome(&mut first), outcome(&mut second)];
    assert!(outcomes[0] != outcomes[1], "{outcomes:?}");
    assert_eq!(running(&mut first).len(), 1);
}

#[test]
fn only_what_the_user_saw_is_ended() {
    let host = host();
    let mut client = host.client();
    let mut claude = elsewhere(&host, ID, OnTerm::Exit);
    let process = claude.process;
    let mut expect_refusal = |claude: &mut FakeClaude, id: &str, process: ExternalProcess, reason: &str| {
        take_over(&mut client, id, process);
        let message = wait_failure(&mut client);
        assert!(message.contains(reason), "{message}");
        std::thread::sleep(Duration::from_millis(500));
        assert!(claude.is_running(), "{reason}");
    };
    expect_refusal(&mut claude, ID, ExternalProcess { started_at: process.started_at - 1, ..process }, "已经结束");
    expect_refusal(&mut claude, OTHER_ID, process, "换了会话");
    expect_refusal(&mut claude, ID, ExternalProcess { pid: std::process::id(), ..process }, "已经结束");
    claude.register("procStart", "Thu Jan  1 00:00:00 2026");
    expect_refusal(&mut claude, ID, process, "已经结束");
}

#[test]
fn sessions_of_other_programs_and_shared_ones_are_only_shown() {
    let host = host();
    let mut client = host.client();
    let mut claude = elsewhere(&host, ID, OnTerm::Exit);
    claude.register("entrypoint", "t3-code");
    let found = list(&mut client);
    assert!(found[0].take_over_blocked.as_ref().unwrap().contains("t3-code"), "{found:?}");
    take_over(&mut client, ID, claude.process);
    assert!(wait_failure(&mut client).contains("t3-code"));

    claude.register("entrypoint", "cli");
    let mut second = elsewhere(&host, ID, OnTerm::Exit);
    let both = wait_list(&mut client, |list| list.len() == 2);
    assert!(both.iter().all(|s| s.take_over_blocked.as_ref().is_some_and(|reason| reason.contains("2 个进程"))), "{both:?}");
    take_over(&mut client, ID, second.process);
    assert!(wait_failure(&mut client).contains("2 个进程"));
    assert!(claude.is_running() && second.is_running());

    second.kill();
    wait_list(&mut client, |list| list.len() == 1 && list[0].take_over_blocked.is_none());
    take_over(&mut client, ID, claude.process);
    client.wait_created();
}

/// Claude Code's own service would start the session again.
#[test]
fn background_sessions_are_only_shown() {
    let host = host();
    let mut client = host.client();
    let mut claude = elsewhere(&host, ID, OnTerm::Exit);
    claude.register("jobId", "11111111");
    claude.register("kind", "bg");
    let found = list(&mut client);
    assert_eq!(found[0].source_label(), "后台任务");
    assert!(found[0].take_over_blocked.as_ref().unwrap().contains("claude stop 11111111"), "{found:?}");
    client.send(TermMessage::OpenProgress { process: claude.process });
    assert_eq!(wait_progress(&mut client).3, ["第一个问题"]);

    take_over(&mut client, ID, claude.process);
    assert!(wait_failure(&mut client).contains("后台任务"));
    std::thread::sleep(Duration::from_millis(500));
    assert!(claude.is_running());
    assert!(running(&mut client).is_empty());
}

#[test]
fn taking_over_goes_on_without_the_client() {
    let host = host();
    let claude = elsewhere(&host, ID, OnTerm::ExitLater);
    let mut client = host.client();
    take_over(&mut client, ID, claude.process);
    claude.wait_asked();
    drop(client);
    let mut client = host.client();
    let mut session = None;
    poll_until(WAIT, || {
        session = running(&mut client).pop();
        session.is_some()
    });
    let session = session.expect("session is started");
    assert_eq!(session.claude_session_id.as_deref(), Some(ID));
    client.attach(session.id, 200, 24);
    client.wait_text(&format!("args=[--resume {ID}]"));
}

#[test]
fn nothing_is_started_by_a_service_that_stops() {
    let mut host = host();
    let mut claude = elsewhere(&host, ID, OnTerm::ExitLater);
    let mut client = host.client();
    take_over(&mut client, ID, claude.process);
    claude.wait_asked();
    host.stop(libc::SIGTERM);
    assert!(poll_until(WAIT, || !claude.is_running()).is_some());
    host.launch();
    let mut client = host.client();
    assert!(client.sessions().is_empty());
    resume(&mut client, ID);
    client.wait_created();
}

#[test]
fn the_last_place_is_enough() {
    let host = host();
    let mut client = host.client();
    let mut claude = elsewhere(&host, ID, OnTerm::ExitLater);
    let ids: Vec<u64> = (0..20)
        .map(|_| {
            client.request(SessionKind::Shell, "~", None, 80, 24);
            client.wait_created().id
        })
        .collect();
    take_over(&mut client, ID, claude.process);
    assert!(wait_failure(&mut client).contains("最多 20 个"));
    assert!(claude.is_running());

    client.send(TermMessage::Close { id: ids[0] });
    client.wait_for("Removed", |msg| matches!(msg, TermMessage::Removed { .. }).then_some(()));
    take_over(&mut client, ID, claude.process);
    // The place is taken while the process exits.
    client.send(TermMessage::Create { kind: SessionKind::Shell, cwd: "~".into(), resume: None, cols: 80, rows: 24 });
    assert_eq!(client.wait_error(), ErrorCode::TooManySessions);
    assert_eq!(client.wait_created().claude_session_id.as_deref(), Some(ID));
    assert_eq!(running(&mut client).len(), 20);
}

#[test]
fn a_session_running_elsewhere_is_not_resumed() {
    let mut host = Host::start_with(|home| {
        fs::create_dir(home.join("项目")).unwrap();
        fs::write(home.join("talks"), "").unwrap();
    });
    let mut client = host.client();
    client.request(SessionKind::Claude, "~", None, 200, 24);
    let info = client.wait_created();
    client.wait_text("args=[--session-id");
    host.stop(libc::SIGTERM);
    host.launch();

    let mut client = host.client();
    let id = info.claude_session_id.unwrap();
    let mut claude = elsewhere(&host, &id, OnTerm::Exit);
    resume(&mut client, &id);
    assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);
    client.send(TermMessage::Restart { id: info.id });
    assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);
    assert!(claude.is_running() && running(&mut client).is_empty());
    claude.kill();
    client.send(TermMessage::Restart { id: info.id });
    client.wait_created();
}

#[test]
fn a_closed_session_can_be_resumed_at_once() {
    let host = Host::start_with(|home| {
        for flag in ["talks", "registers", "lingers"] {
            fs::write(home.join(flag), "").unwrap();
        }
    });
    let mut client = host.client();
    client.request(SessionKind::Claude, "~", None, 200, 24);
    let info = client.wait_created();
    client.wait_text("args=[--session-id");
    let id = info.claude_session_id.unwrap();
    client.send(TermMessage::WatchExternal);
    client.send(TermMessage::Close { id: info.id });
    resume(&mut client, &id);
    client.wait_for("Created", |msg| match msg {
        TermMessage::Created(_) => Some(()),
        TermMessage::ExternalSessions(list) if !list.is_empty() => panic!("its own process is listed: {list:?}"),
        TermMessage::Error { message, .. } => panic!("{message}"),
        _ => None,
    });
    assert!(host.home.path().join("hangup").exists());
    client.wait_text(&format!("args=[--resume {id}]"));
}

#[test]
fn the_conversation_in_use_counts_after_clear() {
    let host = Host::start_with(|home| {
        fs::create_dir(home.join("项目")).unwrap();
        fs::write(home.join("registers"), "").unwrap();
    });
    let mut client = host.client();
    client.request(SessionKind::Claude, "~", None, 200, 24);
    let info = client.wait_created();
    client.wait_text("args=[--session-id");
    say(host.home.path(), ID, "换了会话");
    let dir = host.home.path().join(".claude/sessions");
    let file = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    record["sessionId"] = ID.into();
    fs::write(&file, record.to_string()).unwrap();

    assert_eq!(client.history()[0].active_session, Some(info.id));
    resume(&mut client, ID);
    assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);
    // Started elsewhere at the same time, it cannot be continued here.
    let _claude = elsewhere(&host, ID, OnTerm::Exit);
    let found = list(&mut client);
    assert_eq!((found.len(), found[0].active_session), (1, Some(info.id)));
    assert!(found[0].take_over_blocked.as_ref().unwrap().contains(&format!("会话 {}", info.id)));
}

#[test]
fn a_rebuilt_program_of_the_same_version_is_noticed() {
    let host = Host::start();
    let endpoint = Endpoint::new(host.socket());
    let program = Path::new(BIN).canonicalize().unwrap();
    assert!(poll_until(WAIT, || !runs_other_build(&endpoint, &program)).is_some(), "the service runs this program");

    // The service was started from `installed`, which is then replaced.
    let installed = host.home.path().canonicalize().unwrap().join("sshr-host");
    fs::copy(&program, &installed).unwrap();
    let stamp = host.socket().with_extension("build");
    let recorded = fs::read_to_string(&stamp).unwrap();
    fs::write(&stamp, recorded.replace(program.to_str().unwrap(), installed.to_str().unwrap())).unwrap();
    assert!(!runs_other_build(&endpoint, &installed));
    File::options().append(true).open(&installed).unwrap().write_all(b"rebuilt").unwrap();
    assert!(runs_other_build(&endpoint, &installed));
}
