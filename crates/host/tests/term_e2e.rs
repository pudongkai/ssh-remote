//! Terminal sessions against the real `sessiond`, in a temporary home
//! directory with its own socket and a stand-in for `claude`.
#![cfg(target_os = "macos")]

mod term_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use sshr_host::term::query::running_sessions;
use sshr_proto::local_ipc::{Endpoint, LocalListener, LocalStream};
use sshr_proto::term::{ClientKind, ErrorCode, SessionKind, SessionState, TermHello, MAX_INPUT_LEN};
use sshr_proto::test_support::poll_until;
use sshr_proto::{write_frame, FrameReader, TermMessage, TERM_PROTO_VERSION};
use term_support::{parser, process_exists, Host, WAIT};

/// Command line of a program that ignores hangups and prints its pid.
const STUBBORN: &str = r#"sh -c 'trap "" HUP; echo child=$$=; while :; do sleep 0.1; done'"#;

fn assert_consecutive(numbers: &[u32]) {
    assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1), "gaps or repeats in {numbers:?}");
}

#[test]
fn shell_runs_in_its_directory_and_follows_the_size() {
    let host = Host::start_with(|home| fs::create_dir(home.join("项目")).unwrap());
    let mut client = host.client();
    client.request(SessionKind::Shell, &format!("{}/项目", host.home()), None, 100, 30);
    let id = client.wait_created().id;
    client.run(id, "echo hello-$((40+2)); basename \"$PWD\"; stty size");
    client.wait_text("hello-42\n项目\n30 100");
    client.send(TermMessage::Resize { id, cols: 60, rows: 20 });
    client.run(id, "stty size");
    client.wait_text("20 60");
}

#[test]
fn claude_gets_its_session_id_directory_and_terminal() {
    let host = Host::start_with(|home| fs::create_dir(home.join("带 空格 的项目")).unwrap());
    let mut client = host.client();
    client.request(SessionKind::Claude, "~/带 空格 的项目", None, 200, 24);
    let info = client.wait_created();
    let uuid = info.claude_session_id.expect("Claude session id");
    client.wait_text(&format!("args=[--session-id {uuid}]"));
    client.wait_text("/带 空格 的项目] term=[xterm-256color]");
    assert_eq!(info.title, "带 空格 的项目");
}

#[test]
fn input_bytes_arrive_unchanged() {
    let host = Host::start();
    let mut client = host.client();
    let id = client.shell("~");
    let keys = "\x1b\x1b[Z\x03中文".as_bytes();
    client.run(id, &format!("stty raw -echo; echo READY-$((1+1)); dd bs=1 count={} 2>/dev/null | xxd -p; stty sane", keys.len()));
    client.wait_text("READY-2");
    client.input(id, keys);
    client.wait_text("1b1b5b5a03e4b8ade69687");

    client.run(id, "sleep 100");
    std::thread::sleep(Duration::from_millis(500));
    client.input(id, b"\x03");
    client.run(id, "echo after-$((40+2))");
    client.wait_text("after-42");
}

#[test]
fn session_outlives_its_client() {
    let host = Host::start();
    let mut client = host.client();
    let id = client.shell("~");
    client.run(id, "echo before-$((40+2)); echo pid=$$");
    client.run(id, "i=0; while :; do echo n=$i; i=$((i+1)); sleep 0.2; done");
    client.wait_text("n=2");
    let seen = *client.numbers().last().unwrap();
    drop(client);
    std::thread::sleep(Duration::from_secs(2));

    let mut client = host.client();
    client.attach(id, 80, 24);
    let snapshot = *client.numbers().last().unwrap();
    assert!(snapshot > seen + 5, "{snapshot} after {seen}");
    client.wait_text(&format!("n={}", snapshot + 3));
    assert_consecutive(&client.numbers());
    assert!(client.lines().iter().any(|l| l == "before-42"));
}

#[test]
fn history_is_kept_up_to_the_limit() {
    let host = Host::start();
    let mut client = host.client();
    let id = client.shell("~");
    client.run(id, "for i in {1..6000}; do echo n=$i; done; echo done-$((40+2))");
    client.wait_text("done-42");
    client.attach(id, 80, 24);
    let numbers = client.numbers();
    assert_eq!(numbers.last(), Some(&6000));
    assert!(numbers.len() <= 5024 && numbers.len() > 4900, "{}", numbers.len());
    assert_consecutive(&numbers);
}

#[test]
fn attaching_during_output_loses_and_repeats_nothing() {
    let host = Host::start();
    let mut client = host.client();
    let id = client.shell("~");
    client.run(id, "i=0; while :; do echo n=$i; i=$((i+1)); (( i % 50 )) || sleep 0.01; done");
    client.wait_text("n=100");
    for _ in 0..20 {
        client.attach(id, 80, 24);
        let start = *client.numbers().last().unwrap();
        client.wait_for("more output", |msg| matches!(msg, TermMessage::Output { .. }).then_some(()));
        while client.numbers().last().is_none_or(|&n| n < start + 100) {
            client.next();
        }
        // The last line may still be incomplete.
        let mut numbers = client.numbers();
        numbers.pop();
        assert_consecutive(&numbers);
    }
}

#[test]
fn slow_client_catches_up_with_a_snapshot() {
    let host = Host::start();
    let mut fast = host.client();
    let id = fast.shell("~");

    // This one attaches but does not read.
    let mut slow = LocalStream::connect(&Endpoint::new(host.socket())).unwrap();
    write_frame(&mut slow, &TermMessage::Hello(TermHello::new("slow", ClientKind::Ios))).unwrap();
    write_frame(&mut slow, &TermMessage::Attach { id, cols: 80, rows: 24 }).unwrap();
    std::thread::sleep(Duration::from_millis(300));

    fast.run(id, "yes 0123456789012345678901234567890123456789012345678901234567890123456789 | head -n 120000; echo end-$((40+2))");
    // The prompt after the command is the last thing to reach the screen.
    let finished = "end-42\n$ ";
    fast.wait_text(finished);

    let mut reader = FrameReader::<_, TermMessage>::for_messages(slow.try_clone().unwrap());
    reader.find_magic().unwrap();
    let mut screen = parser(80, 24);
    let mut snapshots = 0;
    let mut received = 0;
    while !(snapshots >= 2 && screen.screen().contents().contains(finished)) {
        match reader.read_message().unwrap().expect("connection stays open") {
            TermMessage::Snapshot { data, .. } => {
                snapshots += 1;
                screen.process(&data);
            }
            TermMessage::Output { data, .. } => {
                received += data.len();
                screen.process(&data);
            }
            _ => {}
        }
    }
    assert!(received < 5 * 1024 * 1024, "{received} bytes of output were queued");
    assert_eq!(screen.screen().contents(), fast.screen.screen().contents());
    slow.shutdown().unwrap();
}

#[test]
fn size_follows_the_client_that_typed_last() {
    let host = Host::start();
    let mut wide = host.client();
    let id = wide.shell("~");
    wide.attach(id, 120, 40);
    let mut narrow = host.client();
    narrow.attach(id, 45, 30);
    narrow.run(id, "stty size");
    narrow.wait_text("30 45");
    wide.run(id, "stty size");
    wide.wait_text("40 120");
    narrow.wait_for("size change", |msg| match msg {
        TermMessage::SessionChanged(info) => ((info.cols, info.rows) == (120, 40)).then_some(()),
        _ => None,
    });
}

#[test]
fn finished_session_keeps_its_screen_until_closed() {
    let host = Host::start();
    let mut client = host.client();
    let mut other = host.client();
    let id = client.shell("~");
    client.run(id, "echo bye-$((40+2)); exit 7");
    client.wait_state(id, SessionState::Exited { code: 7 });
    client.attach(id, 80, 24);
    client.wait_text("bye-42");
    client.input(id, b"x");
    assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);

    let stubborn = client.shell("~");
    client.run(stubborn, STUBBORN);
    let pid = client.child_pid();
    client.send(TermMessage::Close { id: stubborn });
    for c in [&mut client, &mut other] {
        c.wait_for("Removed", |msg| (*msg == TermMessage::Removed { id: stubborn }).then_some(()));
    }
    assert_eq!(client.state(stubborn), None);
    assert!(process_exists(pid), "gets time to finish");
    let took = poll_until(WAIT, || !process_exists(pid)).expect("killed after the grace period");
    assert!(took > Duration::from_secs(1), "{took:?}");
}

#[test]
fn sessions_are_lost_but_restartable_after_the_service_restarts() {
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        let mut host = Host::start_with(|home| fs::write(home.join("talks"), "").unwrap());
        let mut client = host.client();
        client.request(SessionKind::Claude, "~", None, 200, 24);
        let claude = client.wait_created();
        client.wait_text("args=[--session-id");
        let shell = client.shell("~/bin");
        host.stop(signal);
        if signal == libc::SIGTERM {
            assert!(host.home.path().join("hangup").exists(), "claude is told to finish");
        }
        let saved = fs::read(host.socket().with_file_name("sessions.json")).unwrap();
        serde_json::from_slice::<serde_json::Value>(&saved).expect("valid JSON");

        host.launch();
        let mut client = host.client();
        let states: Vec<_> = client.sessions().iter().map(|s| (s.id, s.state)).collect();
        assert_eq!(states, [(claude.id, SessionState::Lost), (shell, SessionState::Lost)]);
        client.send(TermMessage::Attach { id: shell, cols: 80, rows: 24 });
        assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);

        client.screen = parser(200, 24);
        client.send(TermMessage::Restart { id: claude.id });
        assert_eq!(client.wait_created().claude_session_id, claude.claude_session_id);
        client.wait_text(&format!("args=[--resume {}]", claude.claude_session_id.unwrap()));
        client.screen = parser(80, 24);
        client.send(TermMessage::Restart { id: shell });
        assert_eq!(client.wait_created().state, SessionState::Running);
        client.run(shell, "basename \"$PWD\"-$((40+2))");
        client.wait_text("bin-42");
        assert_eq!(client.state(claude.id), Some(SessionState::Running));
        client.send(TermMessage::Restart { id: shell });
        assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);
    }
}

#[test]
fn restarted_claude_runs_in_its_old_directory() {
    let mut host = Host::start_with(|home| {
        fs::write(home.join("talks"), "").unwrap();
        fs::create_dir(home.join("项目")).unwrap();
    });
    let mut client = host.client();
    client.request(SessionKind::Claude, "~/项目", None, 200, 24);
    let info = client.wait_created();
    client.wait_text("args=[--session-id");
    host.stop(libc::SIGKILL);
    host.launch();
    let mut client = host.client();
    client.screen = parser(200, 24);
    client.send(TermMessage::Restart { id: info.id });
    client.wait_text(&format!("args=[--resume {}] cwd=[", info.claude_session_id.unwrap()));
    client.wait_text("/项目] term=[xterm-256color]");
}

#[test]
fn claude_session_without_a_conversation_starts_over() {
    let mut host = Host::start_with(|home| fs::create_dir_all(home.join(".claude/projects")).unwrap());
    let mut client = host.client();
    client.request(SessionKind::Claude, "~", None, 200, 24);
    let info = client.wait_created();
    host.stop(libc::SIGTERM);
    host.launch();
    let mut client = host.client();
    client.screen = parser(200, 24);
    client.send(TermMessage::Restart { id: info.id });
    client.wait_text(&format!("args=[--session-id {}]", info.claude_session_id.unwrap()));
}

#[test]
fn stopping_the_service_leaves_no_program_behind() {
    let mut host = Host::start();
    let mut client = host.client();
    let id = client.shell("~");
    client.run(id, STUBBORN);
    let pid = client.child_pid();
    host.stop(libc::SIGTERM);
    assert!(poll_until(WAIT, || !process_exists(pid)).is_some());
}

#[test]
fn stopping_the_service_lets_programs_finish() {
    let mut host = Host::start();
    let mut client = host.client();
    let id = client.shell("~");
    // Runs below the shell, which itself ends as soon as it is hung up.
    // The terminal can hang up more than once, which must not reach `touch`.
    let program = "trap 'trap \"\" HUP; sleep 1; touch saved; exit' HUP; echo up-$((1+1)); while :; do sleep 0.1; done";
    client.run(id, &format!("sh -c \"{}\"", program.replace('$', "\\$").replace('"', "\\\"")));
    client.wait_text("up-2");
    host.stop(libc::SIGTERM);
    assert!(host.home.path().join("saved").exists());
}

#[test]
fn small_client_does_not_cut_off_a_finished_screen() {
    let host = Host::start();
    let mut client = host.client();
    let id = client.shell("~");
    client.run(id, "printf '%070dEND\\n' 0; exit");
    client.wait_state(id, SessionState::Exited { code: 0 });
    client.attach(id, 40, 10);
    client.attach(id, 80, 24);
    client.wait_text("0END");
}

#[test]
fn damaged_session_list_does_not_stop_the_service() {
    let host = Host::start_with(|home| {
        fs::create_dir(home.join("s")).unwrap();
        fs::set_permissions(home.join("s"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(home.join("s/sessions.json"), "{\"next_id\": 4, \"sess").unwrap();
    });
    let mut client = host.client();
    assert!(client.sessions().is_empty());
    client.shell("~");
}

#[test]
fn only_the_newest_finished_sessions_are_kept() {
    let host = Host::start_with(|home| {
        let session = |id: u64| {
            serde_json::json!({"id": id, "kind": "Shell", "cwd": "/tmp", "claude_session_id": null, "title": "t",
                "created_at": id, "last_active_at": id, "state": {"Exited": {"code": 0}}, "cols": 80, "rows": 24})
        };
        let saved = serde_json::json!({"next_id": 90, "sessions": (1..=50).map(session).collect::<Vec<_>>()});
        fs::create_dir(home.join("s")).unwrap();
        fs::set_permissions(home.join("s"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(home.join("s/sessions.json"), saved.to_string()).unwrap();
    });
    let mut client = host.client();
    let id = client.shell("~");
    assert_eq!(id, 90);
    client.run(id, "exit");
    client.wait_for("oldest session removed", |msg| (*msg == TermMessage::Removed { id: 1 }).then_some(()));
    let sessions = client.sessions();
    assert_eq!(sessions.len(), 50);
    assert!(sessions.iter().any(|s| s.id == id));
}

#[test]
fn history_session_is_resumed_and_marked_active() {
    let uuid = "11111111-2222-4333-8444-555555555555";
    let host = Host::start_with(|home| {
        let dir = home.join(".claude/projects/-demo");
        fs::create_dir_all(&dir).unwrap();
        let record = serde_json::json!({"type": "user", "cwd": home.join("bin"), "message": {"content": "记住暗号"}});
        fs::write(dir.join(format!("{uuid}.jsonl")), record.to_string()).unwrap();
    });
    let mut client = host.client();
    let items = client.history();
    assert_eq!((items.len(), items[0].title.as_str(), items[0].active_session), (1, "记住暗号", None));
    client.request(SessionKind::Claude, &items[0].cwd, Some(uuid.into()), 200, 24);
    let info = client.wait_created();
    client.wait_text(&format!("args=[--resume {uuid}] cwd=["));
    client.wait_text("/bin]");
    assert_eq!(client.history()[0].active_session, Some(info.id));
    assert_eq!(client.sessions()[0].title, "记住暗号");
    client.request(SessionKind::Claude, &items[0].cwd, Some(uuid.into()), 200, 24);
    assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);
    client.request(SessionKind::Claude, "~", Some("x; touch /tmp/evil".into()), 200, 24);
    assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);
}

#[test]
fn bad_requests_are_refused_without_harm() {
    let host = Host::start();
    let mut client = host.client();
    let id = client.shell("~");
    for cwd in ["/no/such/dir", "~/.zshrc"] {
        client.request(SessionKind::Shell, cwd, None, 80, 24);
        assert_eq!(client.wait_error(), ErrorCode::BadDirectory);
    }
    client.input(9999, b"x");
    assert_eq!(client.wait_error(), ErrorCode::NoSuchSession);
    client.input(id, &vec![b'x'; MAX_INPUT_LEN + 1]);
    assert_eq!(client.wait_error(), ErrorCode::InvalidRequest);

    client.run(id, "stty raw -echo; dd bs=1024 count=64 2>/dev/null | wc -c; stty sane; echo got-$((40+2))");
    std::thread::sleep(Duration::from_millis(500));
    client.input(id, &vec![b'x'; MAX_INPUT_LEN]);
    client.wait_text("got-42");

    (1..20).for_each(|_| {
        client.request(SessionKind::Shell, "~", None, 80, 24);
        client.wait_created();
    });
    client.request(SessionKind::Shell, "~", None, 80, 24);
    assert_eq!(client.wait_error(), ErrorCode::TooManySessions);
    let sessions = client.sessions();
    assert_eq!(sessions.len(), 20);
    assert!(sessions.iter().all(|s| s.state == SessionState::Running));
}

#[test]
fn missing_claude_is_reported() {
    let host = Host::start_with(|home| fs::remove_file(home.join("bin/claude")).unwrap());
    let mut client = host.client();
    client.request(SessionKind::Claude, "~", None, 80, 24);
    let id = client.wait_created().id;
    assert_eq!(client.wait_error(), ErrorCode::ClaudeNotFound);
    client.wait_for("Removed", |msg| (*msg == TermMessage::Removed { id }).then_some(()));
    assert!(client.sessions().is_empty());
}

#[test]
fn other_protocol_version_is_turned_away() {
    let host = Host::start();
    let mut good = host.client();
    let mut other =
        host.connect(TermHello { proto_version: TERM_PROTO_VERSION + 1, ..TermHello::new("new", ClientKind::Desktop) });
    assert_eq!(other.wait_error(), ErrorCode::VersionMismatch);
    assert!(other.incoming.recv_timeout(WAIT).is_err_and(|e| e.is_disconnected()));
    good.send(TermMessage::Ping { seq: 7 });
    assert_eq!(good.next(), TermMessage::Pong { seq: 7 });
}

#[test]
fn running_sessions_are_counted() {
    let host = Host::start();
    let endpoint = Endpoint::new(host.socket());
    assert_eq!(running_sessions(&endpoint).unwrap(), 0);
    let mut client = host.client();
    let first = client.shell("~");
    client.shell("~");
    assert_eq!(running_sessions(&endpoint).unwrap(), 2);
    client.run(first, "exit");
    client.wait_state(first, SessionState::Exited { code: 0 });
    assert_eq!(running_sessions(&endpoint).unwrap(), 1, "finished sessions do not count");
}

#[test]
fn a_service_that_does_not_answer_is_not_taken_for_idle() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = Endpoint::new(dir.path().join("s/term.sock"));
    assert!(running_sessions(&endpoint).is_err(), "nothing listens");
    let mut listener = LocalListener::bind(&endpoint).unwrap();
    let silent = std::thread::spawn(move || listener.accept());
    assert!(running_sessions(&endpoint).is_err(), "connected but silent");
    drop(silent.join().unwrap());
}

#[test]
fn directories_are_listed() {
    let host = Host::start();
    let mut client = host.client();
    client.shell("~/bin");
    client.send(TermMessage::ListDirs { path: Some("~".into()) });
    let (recent, path, entries) = client.wait_for("Dirs", |msg| match msg {
        TermMessage::Dirs { recent, path, entries } => Some((recent.clone(), path.clone(), entries.clone())),
        _ => None,
    });
    assert_eq!(recent, [format!("{}/bin", host.home.path().display())]);
    assert_eq!(path.as_deref(), host.home.path().to_str());
    assert_eq!(entries, ["bin", "s"]);
}

#[test]
fn socket_is_private_and_no_network_port_is_opened() {
    let host = Host::start();
    let mut client = host.client();
    client.shell("~");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&host.socket()), 0o600);
    assert_eq!(mode(host.socket().parent().unwrap()), 0o700);
    let lsof = Command::new("/usr/sbin/lsof").args(["-nP", "-a", "-i", "-p", &host.pid().to_string()]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&lsof.stdout), "");
}
