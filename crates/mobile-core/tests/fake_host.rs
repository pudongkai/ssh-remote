//! The client against an SSH server and session service made up here.

mod common;

use std::io;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::host::{session, Fake, Host, Mode};
use common::{hooked, recorder, Event, Events, WAIT};
use sshr_mobile_core::{
    generate_ed25519, Auth, Client, ClientError, Config, ConnectionState, ErrorCode, Failure, SessionKind,
    SessionState, UnsentText,
};
use sshr_proto::term::MAX_INPUT_LEN;
use sshr_proto::TermMessage;

/// Time a connection gets to answer after a network change.
const NETWORK_GRACE: Duration = Duration::from_secs(3);

impl Fake {
    /// A client that is connected and has the session list.
    fn connected(&self) -> (Arc<Client>, Events) {
        let (client, events) = connect(self.config(), true);
        events.connected(WAIT);
        events.until(WAIT, |e| matches!(e, Event::Sessions(_)).then_some(()));
        (client, events)
    }

    fn typed(&self) -> String {
        let requests = self.host.requests.lock().unwrap();
        let typed = requests.iter().filter_map(|r| match r {
            TermMessage::Input { data, .. } => Some(data.as_slice()),
            _ => None,
        });
        String::from_utf8(typed.collect::<Vec<_>>().concat()).unwrap()
    }
}

fn connect(config: Config, accept_host_key: bool) -> (Arc<Client>, Events) {
    let (listener, events) = recorder(accept_host_key);
    let client = Client::new(config, listener).unwrap();
    client.connect();
    (client, events)
}

fn output(events: &Events, wanted: &str) {
    let mut all = String::new();
    events.until(WAIT, |e| {
        if let Event::Output(_, data) = e {
            all.push_str(data);
        }
        all.contains(wanted).then_some(())
    });
}

#[test]
fn unknown_host_is_confirmed_once() {
    let fake = Fake::start(Mode::Service);
    let (_client, events) = connect(Config { host_key: None, ..fake.config() }, true);
    let asked = events.until(WAIT, |e| match e {
        Event::HostKey(fingerprint) => Some(fingerprint.clone()),
        _ => None,
    });
    assert_eq!(asked, fake.fingerprint());
    events.connected(WAIT);
    fake.proxy.cut();
    events.until(WAIT, |e| {
        assert!(!matches!(e, Event::HostKey(_)), "asked again");
        matches!(e, Event::State(ConnectionState::Connected { .. })).then_some(())
    });
}

#[test]
fn unconfirmed_and_changed_hosts_are_refused() {
    let fake = Fake::start(Mode::Service);
    let (_client, events) = connect(Config { host_key: None, ..fake.config() }, false);
    assert_eq!(events.failed().0, Failure::HostKeyMismatch);

    let (_client, events) = connect(Config { host_key: Some("SHA256:other".into()), ..fake.config() }, true);
    let (failure, reason) = events.failed();
    assert_eq!(failure, Failure::HostKeyMismatch);
    assert!(reason.contains(&fake.fingerprint()), "{reason}");
    assert!(fake.host.requests.lock().unwrap().is_empty());
}

#[test]
fn logs_in_with_a_generated_key() {
    let fake = Fake::start(Mode::Service);
    let pair = generate_ed25519("phone".into()).unwrap();
    let config = Config { auth: Auth::Key { private_key_pem: pair.private_key_pem }, ..fake.config() };
    let (client, events) = connect(config, true);
    let (failure, reason) = events.failed();
    assert_eq!(failure, Failure::AuthFailed);
    assert!(reason.contains("authorized_keys"), "{reason}");

    fake.host.authorized.lock().unwrap().push(pair.public_key);
    client.connect();
    events.connected(WAIT);
}

#[test]
fn failures_that_need_the_user_are_not_retried() {
    let fake = Fake::start(Mode::Service);
    let wrong = Config { auth: Auth::Password { password: "wrong".into() }, ..fake.config() };
    assert_eq!(connect(wrong, true).1.failed().0, Failure::AuthFailed);
    for mode in [Mode::OldHost, Mode::Desktop] {
        *fake.host.mode.lock().unwrap() = mode;
        fake.proxy.cut();
        let (_client, events) = connect(fake.config(), true);
        assert_eq!(events.failed().0, Failure::HostTooOld);
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(fake.proxy.connections(), 1);
    }
    let bad = Config { auth: Auth::Key { private_key_pem: "x".into() }, ..fake.config() };
    assert!(matches!(Client::new(bad, recorder(true).0), Err(ClientError::InvalidKey { .. })));
}

#[test]
fn requests_and_answers() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    assert!(client.create(SessionKind::Claude, "/work".into(), None, 60, 20));
    let opened = events.until(WAIT, |e| match e {
        Event::Opened(info) => Some(info.clone()),
        Event::Sessions(list) => {
            assert_eq!(list.iter().map(|s| s.id).collect::<Vec<_>>(), [1, 2, 7]);
            None
        }
        _ => None,
    });
    assert_eq!((opened.id, opened.cwd.as_str()), (7, "/work"));
    assert_eq!(events.snapshot(WAIT), (7, "new".into()));

    assert!(client.input(7, vec![b'x'; MAX_INPUT_LEN + 1]));
    output(&events, &"x".repeat(MAX_INPUT_LEN + 1));
    assert!(!client.input(1, b"not attached".to_vec()));
    assert!(client.list_dirs(Some("/work".into())));
    let dirs = Event::Dirs(vec!["/a".into()], Some("/work".into()), vec!["b".into()]);
    events.until(WAIT, |e| (*e == dirs).then_some(()));
    assert!(client.list_history());
    events.until(WAIT, |e| (*e == Event::History(Vec::new())).then_some(()));
    assert!(client.restart(9));
    events.until(WAIT, |e| matches!(e, Event::Error(ErrorCode::NoSuchSession, _)).then_some(()));
    assert!(client.close_session(7));
    events.until(WAIT, |e| matches!(e, Event::Sessions(list) if list.len() == 2).then_some(()));
    assert!(!client.input(7, b"closed".to_vec()));
}

#[test]
fn reconnects_and_restores_attached_sessions() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    client.attach(1, 80, 24);
    client.attach(2, 80, 24);
    client.resize(1, 50, 24);
    client.detach(2);
    assert_eq!(events.snapshot(WAIT), (1, "screen 1 at 80".into()));
    events.snapshot(WAIT);
    fake.proxy.cut();
    events.reconnecting(Duration::from_secs(2));
    assert_eq!(events.snapshot(Duration::from_secs(5)), (1, "screen 1 at 50".into()));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!events.drain().iter().any(|e| matches!(e, Event::Snapshot(..))), "detached session came back");
}

#[test]
fn dead_connection_is_noticed_after_a_network_change() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    // A working connection survives any number of notifications.
    for _ in 0..20 {
        client.network_changed();
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(events.drain(), []);

    fake.proxy.freeze();
    let start = Instant::now();
    client.network_changed();
    std::thread::sleep(Duration::from_secs(1));
    client.network_changed();
    events.connected(Duration::from_secs(6));
    assert!(start.elapsed() > Duration::from_secs(2), "{:?}", start.elapsed());
}

#[test]
fn silent_connection_is_noticed_without_a_notification() {
    let fake = Fake::start(Mode::Service);
    let (_client, events) = fake.connected();
    fake.proxy.freeze();
    let start = Instant::now();
    events.connected(Duration::from_secs(19));
    assert!(start.elapsed() > Duration::from_secs(9), "{:?}", start.elapsed());
}

#[test]
fn attempt_on_the_old_network_is_given_up() {
    let fake = Fake::start(Mode::Service);
    fake.proxy.freeze_new(true);
    let (client, events) = connect(fake.config(), true);
    std::thread::sleep(Duration::from_millis(500));
    fake.proxy.freeze_new(false);
    client.network_changed();
    events.connected(Duration::from_secs(6));
}

#[test]
fn network_change_ends_the_wait_between_attempts() {
    let fake = Fake::start(Mode::Silent);
    // Nothing listens on this port, so attempts fail at once.
    let (client, events) = connect(Config { port: 1, ..fake.config() }, true);
    // The fifth failure is followed by a wait of 8 seconds.
    for _ in 0..5 {
        events.reconnecting(Duration::from_secs(10));
    }
    client.network_changed();
    events.reconnecting(Duration::from_secs(2));
}

#[test]
fn keys_are_dropped_and_submitted_text_waits_while_disconnected() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    client.attach(1, 80, 24);
    events.snapshot(WAIT);
    assert!(client.input(1, b"a".to_vec()));
    output(&events, "a");

    *fake.host.mode.lock().unwrap() = Mode::Silent;
    fake.proxy.cut();
    events.reconnecting(WAIT);
    assert!(!client.input(1, b"dropped".to_vec()));
    assert!(client.submit(1, "two\nlines".into(), true));
    assert!(!client.submit(2, "to a finished session".into(), true));

    *fake.host.mode.lock().unwrap() = Mode::Service;
    fake.proxy.cut();
    events.snapshot(WAIT);
    output(&events, "\r");
    assert_eq!(fake.typed(), "a\x1b[200~two\rlines\x1b[201~\r");
}

#[test]
fn text_for_a_session_that_ended_comes_back() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    assert!(client.submit(1, "hello".into(), true), "waits for the snapshot");
    *fake.host.sessions.lock().unwrap() = vec![session(1, SessionState::Lost)];
    fake.proxy.cut();
    events.until(WAIT, |e| (*e == Event::Unsent(1, "hello".into(), false)).then_some(()));
    assert_eq!(fake.typed(), "");
}

#[test]
fn disconnect_is_final_until_the_next_connect() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    client.attach(1, 80, 24);
    events.snapshot(WAIT);
    client.connect();
    client.disconnect();
    client.disconnect();
    assert!(!client.list_history());
    events.drain();
    fake.proxy.cut();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!((events.drain(), fake.proxy.connections()), (Vec::new(), 0));
    client.connect();
    assert_eq!(events.snapshot(WAIT).0, 1);
}

#[test]
fn text_submitted_to_a_dead_connection_is_not_lost() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    client.attach(1, 80, 24);
    events.snapshot(WAIT);
    fake.proxy.freeze();
    assert!(client.submit(1, "before".into(), false));
    client.network_changed();
    // Wait until the client has taken note.
    std::thread::sleep(Duration::from_millis(300));
    assert!(client.submit(1, "after".into(), false));
    events.until(WAIT, |e| (*e == Event::Unsent(1, "before".into(), true)).then_some(()));
    output(&events, "\r");
    assert_eq!(fake.typed(), "after\r");
    assert!(!events.drain().iter().any(|e| matches!(e, Event::Unsent(..))));
}

#[test]
fn text_is_handed_back_when_the_app_disconnects() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    client.attach(1, 80, 24);
    events.snapshot(WAIT);
    fake.proxy.freeze();
    assert!(client.submit(1, "x".into(), false));
    assert_eq!(client.disconnect(), [UnsentText { id: 1, text: "x".into() }]);
    assert_eq!(client.disconnect(), []);
}

#[test]
fn text_is_typed_in_the_order_it_was_submitted() {
    let fake = Fake::start(Mode::Service);
    let (listener, events) = hooked(|event, client| {
        if matches!(event, Event::Snapshot(..)) {
            assert!(client.submit(1, "second".into(), false));
        }
    });
    let client = Client::new(fake.config(), listener.clone()).unwrap();
    *listener.client.lock().unwrap() = Some(client.clone());
    client.connect();
    events.until(WAIT, |e| matches!(e, Event::Sessions(_)).then_some(()));
    assert!(client.submit(1, "first".into(), false));
    client.attach(1, 80, 24);
    output(&events, "second\r");
    assert_eq!(fake.typed(), "first\rsecond\r");
}

#[test]
fn notifications_while_logging_in_do_not_end_the_connection() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = connect(fake.config(), true);
    for _ in 0..150 {
        client.network_changed();
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(NETWORK_GRACE + Duration::from_secs(1));
    let seen = events.drain();
    assert!(!seen.iter().any(|e| matches!(e, Event::State(ConnectionState::Reconnecting { .. }))), "{seen:#?}");
    assert_eq!(fake.proxy.connections(), 1);
}

#[test]
fn confirmed_text_does_not_come_back() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    client.attach(1, 80, 24);
    events.snapshot(WAIT);
    client.network_changed();
    assert!(client.submit(1, "x".into(), false));
    output(&events, "\r");
    std::thread::sleep(Duration::from_millis(300));
    fake.proxy.cut();
    events.until(WAIT, |e| {
        assert!(!matches!(e, Event::Unsent(..)));
        matches!(e, Event::Snapshot(..)).then_some(())
    });
    assert_eq!(fake.typed(), "x\r");
}

#[test]
fn leaving_a_session_returns_waiting_text() {
    let fake = Fake::start(Mode::Service);
    let (client, events) = fake.connected();
    assert!(client.submit(1, "old".into(), true), "waits for the snapshot");
    assert_eq!(client.detach(1), ["old"]);
    client.attach(1, 80, 24);
    events.snapshot(WAIT);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(fake.typed(), "");
}

/// Notifications that arrive together concern the attempt under way, not
/// the one after it.
#[test]
fn repeated_notifications_do_not_shorten_the_next_attempt() {
    let fake = Fake::start(Mode::Silent);
    let (client, events) = connect(fake.config(), true);
    for _ in 0..2 {
        std::thread::sleep(Duration::from_millis(500));
        client.network_changed();
    }
    std::thread::sleep(Duration::from_secs(7));
    assert_eq!(fake.proxy.connections(), 2, "{:#?}", events.drain());
}

#[test]
fn slow_listener_does_not_end_a_working_connection() {
    let fake = Fake::start(Mode::Service);
    let (listener, events) = hooked(|event, client| match event {
        Event::Snapshot(..) => {
            client.network_changed();
            client.list_history();
            std::thread::sleep(NETWORK_GRACE + Duration::from_millis(300));
        }
        Event::History(_) => std::thread::sleep(NETWORK_GRACE + Duration::from_millis(300)),
        _ => {}
    });
    let client = Client::new(fake.config(), listener.clone()).unwrap();
    *listener.client.lock().unwrap() = Some(client.clone());
    client.attach(1, 80, 24);
    client.connect();
    std::thread::sleep(Duration::from_secs(8));
    let seen = events.drain();
    assert!(!seen.iter().any(|e| matches!(e, Event::State(ConnectionState::Reconnecting { .. }))), "{seen:#?}");
}

#[test]
fn listener_may_connect_again_after_a_failure() {
    let fake = Fake::start(Mode::Service);
    let pair = generate_ed25519("phone".into()).unwrap();
    let (host, public_key) = (fake.host.clone(), pair.public_key);
    let (listener, events) = hooked(move |event, client| {
        if matches!(event, Event::State(ConnectionState::Failed { .. })) {
            host.authorized.lock().unwrap().push(public_key.clone());
            client.connect();
        }
    });
    let config = Config { auth: Auth::Key { private_key_pem: pair.private_key_pem }, ..fake.config() };
    let client = Client::new(config, listener.clone()).unwrap();
    *listener.client.lock().unwrap() = Some(client.clone());
    client.connect();
    events.connected(WAIT);
}

/// A host that stops answering during the key exchange must not keep the
/// connection open for good.
#[test]
fn abandoned_handshake_is_closed() {
    use std::io::Write;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (client, _events) = connect(Config { port, ..Fake::start(Mode::Silent).config() }, true);
    let mut stream = listener.accept().unwrap().0;
    stream.write_all(b"SSH-2.0-test\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    client.disconnect();
    stream.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
    let closed = std::io::copy(&mut stream, &mut std::io::sink());
    let timed_out = closed.is_err_and(|e| matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut));
    assert!(!timed_out, "still open");
}

/// The app may call the client, and drop it, from inside a listener call.
#[test]
fn listener_may_use_the_client() {
    let fake = Fake::start(Mode::Service);
    let (listener, events) = hooked(|event, client| {
        if let Event::Sessions(list) = event {
            client.attach(list[0].id, 80, 24);
        }
    });
    let client = Client::new(fake.config(), listener.clone()).unwrap();
    *listener.client.lock().unwrap() = Some(client.clone());
    client.connect();
    events.snapshot(WAIT);
    // From here on only the listener holds the client, and lets go of it
    // while it is being told something.
    listener.release_on_output.store(true, Ordering::Relaxed);
    assert!(client.input(1, b"x".to_vec()));
    drop(client);
    output(&events, "x");
    fake.proxy.cut();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(fake.proxy.connections(), 0);
}

/// Ids and states in the next session list the app is told about.
fn next_list(events: &Events) -> Vec<(u64, SessionState)> {
    events.until(WAIT, |e| match e {
        Event::Sessions(list) => Some(list.iter().map(|s| (s.id, s.state)).collect()),
        _ => None,
    })
}

/// A host that announces changes between its greeting and the session list,
/// and whose list was made before those changes.
fn host_with_early_changes() -> Fake {
    let script = |host: &Host, msg: &TermMessage| match msg {
        TermMessage::ListSessions => Some(vec![
            TermMessage::SessionChanged(session(3, SessionState::Running)),
            TermMessage::SessionChanged(session(4, SessionState::Running)),
            TermMessage::SessionChanged(session(3, SessionState::Exited { code: 1 })),
            TermMessage::Removed { id: 2 },
            TermMessage::Sessions(host.sessions.lock().unwrap().clone()),
        ]),
        _ => None,
    };
    Fake::with_script(Mode::Service, Box::new(script))
}

const AFTER_EARLY_CHANGES: [(u64, SessionState); 3] =
    [(1, SessionState::Running), (3, SessionState::Exited { code: 1 }), (4, SessionState::Running)];

#[test]
fn changes_before_the_first_list_are_reported_with_it() {
    let fake = host_with_early_changes();
    let (_client, events) = connect(fake.config(), true);
    events.connected(WAIT);
    assert_eq!(next_list(&events), AFTER_EARLY_CHANGES);
}

#[test]
fn changes_before_the_list_of_a_new_connection_are_reported_with_it() {
    let fake = host_with_early_changes();
    let (_client, events) = connect(fake.config(), true);
    events.connected(WAIT);
    next_list(&events);
    fake.host.sessions.lock().unwrap().push(session(5, SessionState::Running));
    fake.proxy.cut();
    // What was reported on the old connection does not matter here.
    events.reconnecting(WAIT);
    events.connected(WAIT);
    let ids: Vec<u64> = next_list(&events).iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, [1, 5, 3, 4]);
}

#[test]
fn a_session_opened_before_the_first_list_is_reported_after_it() {
    let fake = Fake::start(Mode::Service);
    let (listener, events) = hooked(|event, client| {
        // Asked for before the client asks for the list.
        if matches!(event, Event::State(ConnectionState::Connected { .. })) {
            client.create(SessionKind::Shell, "~".into(), None, 80, 24);
        }
    });
    let client = Client::new(fake.config(), listener.clone()).unwrap();
    *listener.client.lock().unwrap() = Some(client.clone());
    client.connect();
    events.connected(WAIT);
    let mut told = Vec::new();
    events.until(WAIT, |e| {
        told.push(match e {
            Event::Sessions(list) => format!("sessions {:?}", list.iter().map(|s| s.id).collect::<Vec<_>>()),
            Event::Opened(info) => format!("opened {}", info.id),
            Event::Snapshot(id, _) => format!("snapshot {id}"),
            other => format!("{other:?}"),
        });
        matches!(e, Event::Snapshot(..)).then_some(())
    });
    assert_eq!(told, ["sessions [1, 2, 7]", "opened 7", "snapshot 7"]);
    client.disconnect();
    listener.client.lock().unwrap().take();
}

#[test]
fn a_change_before_the_list_keeps_the_followed_session() {
    let script = |host: &Host, msg: &TermMessage| {
        let sessions = host.sessions.lock().unwrap().clone();
        let restarted = matches!(msg, TermMessage::ListSessions) && sessions[0].state == SessionState::Lost;
        restarted.then(|| {
            vec![TermMessage::SessionChanged(session(1, SessionState::Running)), TermMessage::Sessions(sessions)]
        })
    };
    let fake = Fake::with_script(Mode::Service, Box::new(script));
    let (client, events) = fake.connected();
    client.attach(1, 80, 24);
    events.snapshot(WAIT);
    *fake.host.sessions.lock().unwrap() = vec![session(1, SessionState::Lost)];
    fake.proxy.cut();
    events.reconnecting(WAIT);
    assert!(client.submit(1, "waits".into(), false));
    let mut typed = String::new();
    events.until(WAIT, |e| {
        assert!(!matches!(e, Event::Unsent(..)), "{e:?}");
        if let Event::Output(1, data) = e {
            typed.push_str(data);
        }
        typed.contains("waits\r").then_some(())
    });
}
