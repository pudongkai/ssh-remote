//! Claude sessions that run elsewhere on the host, whose service is made up
//! here.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::host::{session, Fake, Mode};
use common::{recorder, Event, Events, WAIT};
use sshr_mobile_core::{
    Client, ConnectionState, ExternalInfo, ExternalProcess, ExternalSession, ExternalStatus, HistoryItem, ProgressItem,
    ProgressKind, ProgressState, ProgressUpdate, SessionInfo, SessionKind, SessionState,
};
use sshr_proto::term::TermHelloAck;
use sshr_proto::TermMessage;

const PROCESS: ExternalProcess = ExternalProcess { pid: 5, started_at: 9 };

fn external(claude_session_id: &str, process: ExternalProcess) -> ExternalSession {
    ExternalSession {
        process,
        claude_session_id: claude_session_id.into(),
        title: "修复登录".into(),
        cwd: "/src".into(),
        app: "cli".into(),
        status: ExternalStatus::Busy,
        active_session: None,
        take_over_blocked: None,
    }
}

fn item(text: &str) -> ProgressItem {
    ProgressItem { at: 1, kind: ProgressKind::Assistant, text: text.into() }
}

fn progress(reset: bool, state: ProgressState, texts: &[&str]) -> TermMessage {
    TermMessage::Progress { process: PROCESS, reset, state, items: texts.iter().map(|text| item(text)).collect() }
}

/// A host with one session elsewhere and a history of two.
fn host(version: &str) -> Fake {
    let history = |id: &str| HistoryItem {
        claude_session_id: id.into(),
        cwd: "/src".into(),
        title: id.into(),
        updated_at: 1,
        active_session: None,
    };
    let fake = Fake::with_script(
        Mode::Service,
        Box::new(move |host, request| {
            if matches!(request, TermMessage::OpenProgress { .. }) {
                let mut answers = vec![progress(true, ProgressState::Live, &["one", "two"])];
                if host.requests.lock().unwrap().contains(&TermMessage::CloseProgress) {
                    // Was on its way when the client opened it again.
                    answers.insert(0, progress(false, ProgressState::Live, &["late"]));
                }
                return Some(answers);
            }
            Some(vec![match request {
                TermMessage::WatchExternal => TermMessage::ExternalSessions(vec![external("a", PROCESS)]),
                TermMessage::ListHistory => TermMessage::History(vec![history("a"), history("b")]),
                _ => return None,
            }])
        }),
    );
    *fake.host.version.lock().unwrap() = version.into();
    fake
}

fn supporting_host() -> Fake {
    host(&TermHelloAck::tagged_version("0.4.1"))
}

fn connect(fake: &Fake) -> (Arc<Client>, Events) {
    let (listener, events) = recorder(true);
    let client = Client::new(fake.config(), listener).unwrap();
    client.connect();
    events.until(WAIT, |e| matches!(e, Event::Sessions(_)).then_some(()));
    (client, events)
}

fn next_external(events: &Events) -> Vec<ExternalInfo> {
    events.until(WAIT, |e| match e {
        Event::External(list) => Some(list.clone()),
        _ => None,
    })
}

fn next_history(events: &Events) -> Vec<String> {
    events.until(WAIT, |e| match e {
        Event::History(items) => Some(items.iter().map(|i| i.claude_session_id.clone()).collect()),
        _ => None,
    })
}

fn next_progress(events: &Events) -> ProgressUpdate {
    events.until(WAIT, |e| match e {
        Event::Progress(update) => Some(update.clone()),
        _ => None,
    })
}

fn requests(fake: &Fake, wanted: impl Fn(&TermMessage) -> bool) -> usize {
    fake.host.requests.lock().unwrap().iter().filter(|r| wanted(r)).count()
}

fn is_new(request: &TermMessage) -> bool {
    matches!(
        request,
        TermMessage::WatchExternal
            | TermMessage::OpenProgress { .. }
            | TermMessage::CloseProgress
            | TermMessage::TakeOver { .. }
    )
}

#[test]
fn sessions_elsewhere_are_described_and_left_out_of_the_history() {
    let fake = supporting_host();
    let (client, events) = connect(&fake);
    let list = next_external(&events);
    assert_eq!(list[0].session, external("a", PROCESS));
    assert_eq!((list[0].source.as_str(), list[0].status.as_deref(), &list[0].shared), ("终端", Some("忙"), &None));
    assert!(list[0].take_over_prompt.contains("修复登录"));
    client.list_history();
    assert_eq!(next_history(&events), ["b"]);

    fake.host.push(&TermMessage::ExternalSessions(Vec::new()));
    assert_eq!(next_external(&events), []);
    assert_eq!(next_history(&events), ["a", "b"], "told again when the other list changes");
}

#[test]
fn nothing_new_is_sent_to_an_older_host() {
    let fake = host("0.4.1");
    let (client, events) = connect(&fake);
    assert!(!client.open_progress(PROCESS));
    assert!(!client.take_over("a".into(), PROCESS, 80, 24));
    assert!(!client.close_progress());
    client.list_history();
    assert_eq!(next_history(&events), ["a", "b"]);
    assert_eq!(requests(&fake, is_new), 0);
}

#[test]
fn an_older_version_after_a_reconnect_has_no_sessions_elsewhere() {
    let fake = supporting_host();
    let (client, events) = connect(&fake);
    next_external(&events);
    client.open_progress(PROCESS);
    next_progress(&events);
    *fake.host.version.lock().unwrap() = "0.4.1".into();
    let before = requests(&fake, is_new);
    fake.proxy.cut();
    assert_eq!(next_external(&events), []);
    events.connected(WAIT);
    events.until(WAIT, |e| matches!(e, Event::Sessions(_)).then_some(()));
    assert_eq!(requests(&fake, is_new), before);
}

#[test]
fn progress_is_followed_across_a_reconnect_until_it_ends() {
    let fake = supporting_host();
    let (client, events) = connect(&fake);
    assert!(client.open_progress(PROCESS));
    let first = ProgressUpdate {
        process: PROCESS,
        state: ProgressState::Live,
        cleared: true,
        dropped: 0,
        added: vec![item("one"), item("two")],
    };
    assert_eq!(next_progress(&events), first);
    fake.host.push(&progress(false, ProgressState::Live, &["three"]));
    assert_eq!(next_progress(&events), ProgressUpdate { cleared: false, added: vec![item("three")], ..first.clone() });

    fake.proxy.cut();
    events.reconnecting(WAIT);
    assert_eq!(next_progress(&events), first);
    fake.host.push(&progress(false, ProgressState::Ended, &[]));
    assert_eq!(next_progress(&events).state, ProgressState::Ended);
    fake.proxy.cut();
    events.reconnecting(WAIT);
    next_external(&events);
    assert_eq!(requests(&fake, |r| matches!(r, TermMessage::OpenProgress { .. })), 2);
}

#[test]
fn progress_that_was_closed_or_opened_again_is_not_mixed_up() {
    let fake = supporting_host();
    let (client, events) = connect(&fake);
    for _ in 0..2 {
        client.open_progress(PROCESS);
        assert_eq!(next_progress(&events).added, [item("one"), item("two")]);
        client.close_progress();
    }
    fake.host.push(&progress(false, ProgressState::Live, &["late"]));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!events.drain().iter().any(|e| matches!(e, Event::Progress(_))));
}

#[test]
fn a_session_that_cannot_be_continued_is_reported() {
    let fake = supporting_host();
    let (client, events) = connect(&fake);
    assert!(client.take_over("a".into(), PROCESS, 60, 20));
    let sent = TermMessage::TakeOver { claude_session_id: "a".into(), process: PROCESS, cols: 60, rows: 20 };
    fake.host.push(&TermMessage::TakeOverFailed { claude_session_id: "a".into(), message: "还没有退出".into() });
    events.until(WAIT, |e| (*e == Event::TakeOverFailed("a".into(), "还没有退出".into())).then_some(()));
    assert_eq!(requests(&fake, |r| *r == sent), 1);

    fake.proxy.cut();
    events.connected(WAIT);
    events.until(WAIT, |e| matches!(e, Event::Sessions(_)).then_some(()));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!events.drain().iter().any(|e| matches!(e, Event::TakeOverFailed(..))), "answered already");
}

/// Loses the connection while a session is being continued.
fn lose_the_result(sessions: Vec<SessionInfo>) -> (Fake, Arc<Client>, Events) {
    let fake = supporting_host();
    let (client, events) = connect(&fake);
    assert!(client.take_over("a".into(), PROCESS, 60, 20));
    events.drain();
    *fake.host.sessions.lock().unwrap() = sessions;
    fake.proxy.cut();
    (fake, client, events)
}

fn continued(id: u64, state: SessionState) -> SessionInfo {
    SessionInfo { claude_session_id: Some("a".into()), ..session(id, state) }
}

fn next_opened(events: &Events) -> u64 {
    events.until(WAIT, |e| match e {
        Event::Opened(info) => Some(info.id),
        Event::TakeOverFailed(..) => panic!("{e:?}"),
        _ => None,
    })
}

#[test]
fn a_session_continued_while_disconnected_is_opened() {
    let sessions = vec![continued(1, SessionState::Lost), continued(2, SessionState::Running)];
    let (_fake, _client, events) = lose_the_result(sessions);
    assert_eq!(next_opened(&events), 2);
    assert_eq!(events.snapshot(WAIT), (2, "screen 2 at 60".into()));
}

#[test]
fn a_session_continued_after_the_reconnect_is_opened() {
    let (fake, _client, events) = lose_the_result(vec![session(1, SessionState::Running)]);
    events.connected(WAIT);
    events.until(WAIT, |e| matches!(e, Event::Sessions(_)).then_some(()));
    std::thread::sleep(Duration::from_secs(1));
    fake.host.push(&TermMessage::SessionChanged(continued(2, SessionState::Running)));
    assert_eq!(next_opened(&events), 2);
    assert_eq!(events.snapshot(WAIT), (2, "screen 2 at 60".into()));
}

#[test]
fn a_session_resumed_by_hand_is_opened_once() {
    let (fake, client, events) = lose_the_result(vec![session(1, SessionState::Running)]);
    events.connected(WAIT);
    events.until(WAIT, |e| matches!(e, Event::Sessions(_)).then_some(()));
    assert!(client.create(SessionKind::Claude, "/src".into(), Some("a".into()), 60, 20));
    fake.host.push(&TermMessage::SessionChanged(continued(9, SessionState::Running)));
    std::thread::sleep(Duration::from_millis(500));
    let opened = events.drain().into_iter().filter(|e| matches!(e, Event::Opened(_))).count();
    assert_eq!(opened, 1, "only by the answer to the request");
    assert_eq!(requests(&fake, |r| matches!(r, TermMessage::Attach { id: 9, .. })), 0);
}

/// Waits as long as users do.
#[test]
fn a_lost_result_is_reported_once_after_a_while() {
    let (fake, _client, events) = lose_the_result(vec![session(1, SessionState::Running)]);
    events.connected(WAIT);
    let connected = Instant::now();
    let message = events.until(WAIT * 2, |e| match e {
        Event::TakeOverFailed(id, message) if id == "a" => Some(message.clone()),
        _ => None,
    });
    assert!(message.contains("没有收到"), "{message}");
    let waited = connected.elapsed();
    assert!(waited > Duration::from_secs(25) && waited < Duration::from_secs(35), "{waited:?}");
    fake.proxy.cut();
    events.connected(WAIT);
    fake.host.push(&TermMessage::SessionChanged(continued(2, SessionState::Running)));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!events.drain().iter().any(|e| matches!(e, Event::TakeOverFailed(..) | Event::Opened(_))));
}

#[test]
fn leaving_the_host_forgets_the_session_being_continued() {
    let fake = supporting_host();
    let (client, events) = connect(&fake);
    assert!(client.take_over("a".into(), PROCESS, 60, 20));
    client.disconnect();
    events.drain();
    client.connect();
    events.until(WAIT, |e| matches!(e, Event::State(ConnectionState::Connected { .. })).then_some(()));
    next_external(&events);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!events.drain().iter().any(|e| matches!(e, Event::TakeOverFailed(..))));
}
