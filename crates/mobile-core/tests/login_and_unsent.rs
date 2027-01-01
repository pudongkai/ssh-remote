//! Refused logins, and text on its way when the connection or a session ends.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::host::{session, Fake, Mode};
use common::{hooked, recorder, Event, Events, WAIT};
use sshr_mobile_core::{generate_ed25519, Auth, Client, Config, Failure, SessionState, UnsentText};

/// Longer than the wait before the second attempt after a lost connection.
const NO_RETRY: Duration = Duration::from_millis(1500);

fn connect(config: Config, accept_host_key: bool) -> (Arc<Client>, Events) {
    let (listener, events) = recorder(accept_host_key);
    let client = Client::new(config, listener).unwrap();
    client.connect();
    (client, events)
}

/// Fails to log in with `config`, for good, and returns the passwords the
/// host received.
fn refused(change: impl FnOnce(Config) -> Config, accept_host_key: bool, expected: Failure) -> Vec<String> {
    let fake = Fake::start(Mode::Service);
    let (_client, events) = connect(change(fake.config()), accept_host_key);
    let (failure, reason) = events.failed();
    assert_eq!(failure, expected);
    assert!(!reason.is_empty());
    std::thread::sleep(NO_RETRY);
    assert_eq!(fake.proxy.connections(), 1, "tried again");
    let passwords = fake.host.passwords.lock().unwrap().clone();
    passwords
}

#[test]
fn a_refused_login_is_final() {
    let wrong = |config| Config { auth: Auth::Password { password: "wrong".into() }, ..config };
    assert_eq!(refused(wrong, true, Failure::AuthFailed), ["wrong"]);
}

#[test]
fn a_host_that_is_not_trusted_gets_no_password() {
    let unknown = |config| Config { host_key: None, ..config };
    assert!(refused(unknown, false, Failure::HostKeyMismatch).is_empty());
    let changed = |config| Config { host_key: Some("SHA256:other".into()), ..config };
    assert!(refused(changed, true, Failure::HostKeyMismatch).is_empty());
}

#[test]
fn a_network_change_starts_the_next_attempt_within_a_second() {
    let fake = Fake::start(Mode::Service);
    // Nothing listens on this port, so attempts fail at once.
    let (client, events) = connect(Config { port: 1, ..fake.config() }, true);
    // The fourth failure is followed by a wait of 4 seconds.
    for _ in 0..4 {
        events.reconnecting(Duration::from_secs(10));
    }
    let start = Instant::now();
    client.network_changed();
    events.reconnecting(WAIT);
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
}

// Setting the file mode that ssh-keygen insists on needs Unix.
#[cfg(unix)]
#[test]
fn ssh_keygen_derives_the_same_public_key() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let pair = generate_ed25519("phone".into()).unwrap();
    let path = std::env::temp_dir().join(format!("sshr-test-key-{}", std::process::id()));
    std::fs::write(&path, &pair.private_key_pem).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let out = Command::new("ssh-keygen").arg("-y").arg("-f").arg(&path).output().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let derived = String::from_utf8(out.stdout).unwrap();
    let key = |line: &str| line.split_whitespace().take(2).map(String::from).collect::<Vec<_>>();
    assert!(pair.public_key.starts_with("ssh-ed25519 "));
    assert_eq!(key(&derived), key(&pair.public_key));
}

#[test]
fn sessions_come_back_after_a_login_that_failed() {
    let fake = Fake::start(Mode::Service);
    let pair = generate_ed25519("phone".into()).unwrap();
    let config = Config { auth: Auth::Key { private_key_pem: pair.private_key_pem }, ..fake.config() };
    fake.host.authorized.lock().unwrap().push(pair.public_key.clone());
    let (client, events) = connect(config, true);
    events.connected(WAIT);
    client.attach(1, 80, 24);
    events.snapshot(WAIT);

    fake.host.authorized.lock().unwrap().clear();
    fake.proxy.cut();
    assert_eq!(events.failed().0, Failure::AuthFailed);
    fake.host.authorized.lock().unwrap().push(pair.public_key);
    client.connect();
    assert_eq!(events.snapshot(WAIT), (1, "screen 1 at 80".into()));
}

/// What `disconnect` returned, once the listener called it.
type HandedBack = Mutex<Option<Vec<UnsentText>>>;

/// Connects a client that the listener disconnects as soon as `leave` says so.
/// Returns what `disconnect` handed back.
fn leaving_when(fake: &Fake, leave: fn(&Event) -> bool) -> (Arc<Client>, Events, Arc<HandedBack>) {
    let handed_back = Arc::new(Mutex::new(None));
    let result = handed_back.clone();
    let (listener, events) = hooked(move |event, client| {
        if leave(event) {
            result.lock().unwrap().get_or_insert_with(|| client.disconnect());
        }
    });
    let client = Client::new(fake.config(), listener.clone()).unwrap();
    *listener.client.lock().unwrap() = Some(client.clone());
    client.connect();
    events.connected(WAIT);
    events.until(WAIT, |e| matches!(e, Event::Sessions(_)).then_some(()));
    (client, events, handed_back)
}

/// All texts that the app got back, either way.
fn returned(events: &Events, handed_back: &HandedBack) -> Vec<String> {
    wait_until_left(handed_back);
    std::thread::sleep(Duration::from_millis(500));
    let told = events.drain().into_iter().filter_map(|e| match e {
        Event::Unsent(_, text, _) => Some(text),
        _ => None,
    });
    let mut all: Vec<String> = told.collect();
    all.extend(handed_back.lock().unwrap().take().unwrap().into_iter().map(|u| u.text));
    all.sort();
    all
}

fn wait_until_left(handed_back: &HandedBack) {
    let deadline = Instant::now() + WAIT;
    while handed_back.lock().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the listener did not disconnect");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn leaving_while_text_is_handed_back_loses_none_of_it() {
    let fake = Fake::start(Mode::Service);
    let (client, events, handed_back) = leaving_when(&fake, |e| matches!(e, Event::Unsent(..)));
    client.attach(1, 80, 24);
    events.snapshot(WAIT);
    fake.proxy.freeze();
    assert!(client.submit(1, "one".into(), false));
    assert!(client.submit(1, "two".into(), false));
    fake.proxy.cut();
    assert_eq!(returned(&events, &handed_back), ["one", "two"]);
}

#[test]
fn leaving_when_the_session_ends_does_not_lose_waiting_text() {
    let fake = Fake::start(Mode::Service);
    let lost = |e: &Event| matches!(e, Event::Sessions(list) if list[0].state == SessionState::Lost);
    let (client, events, handed_back) = leaving_when(&fake, lost);
    assert!(client.submit(1, "waits for the snapshot".into(), false));
    *fake.host.sessions.lock().unwrap() = vec![session(1, SessionState::Lost)];
    fake.proxy.cut();
    wait_until_left(&handed_back);
    // The app also takes back what waits for the session it leaves.
    let mut all = client.detach(1);
    all.extend(returned(&events, &handed_back));
    assert_eq!(all, ["waits for the snapshot"]);
}
