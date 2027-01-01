//! The client against a real sshd and the installed session service.
//!
//! Runs only with `SSHR_TEST_SSH_TARGET=<user>@<host>[:port]`. Logs in with
//! `SSHR_TEST_SSH_KEY`, by default `~/.ssh/id_ed25519`, which must have no
//! passphrase. Uses a session of its own and closes it again.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{recorder, Event, Events, Proxy, WAIT};
use sshr_mobile_core::{generate_ed25519, Auth, Client, Config, Failure, SessionKind};

/// Time to restore the screen after the network is back.
const RECOVERY: Duration = Duration::from_secs(10);

struct Setup {
    proxy: Proxy,
    config: Config,
}

fn setup() -> Option<Setup> {
    let Ok(target) = std::env::var("SSHR_TEST_SSH_TARGET") else {
        eprintln!("skipped: SSHR_TEST_SSH_TARGET is not set");
        return None;
    };
    let (user, host) = target.split_once('@').expect("SSHR_TEST_SSH_TARGET is <user>@<host>[:port]");
    let address = if host.contains(':') { host.to_string() } else { format!("{host}:22") };
    let key_file = std::env::var("SSHR_TEST_SSH_KEY")
        .unwrap_or_else(|_| format!("{}/.ssh/id_ed25519", std::env::var("HOME").unwrap()));
    let private_key_pem = std::fs::read_to_string(&key_file).unwrap_or_else(|e| panic!("{key_file}: {e}"));
    let proxy = Proxy::start(address);
    let config = Config {
        host: "127.0.0.1".into(),
        port: proxy.port,
        user: user.into(),
        auth: Auth::Key { private_key_pem },
        host_key: None,
        device_name: "sshr-mobile-core test".into(),
    };
    Some(Setup { proxy, config })
}

/// Closes the session at the end, even if the test fails.
struct OwnSession {
    client: Arc<Client>,
    id: u64,
}

impl Drop for OwnSession {
    fn drop(&mut self) {
        let sent = self.client.close_session(self.id);
        eprintln!("closing session {}: {sent}", self.id);
        // Dropping the client would cut the connection before this is sent.
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Waits for `wanted` on the terminal, in a snapshot or in output.
#[track_caller]
fn wait_text(events: &Events, wanted: &str, within: Duration) {
    let mut screen = String::new();
    events.until(within, |e| {
        match e {
            Event::Snapshot(_, data) => screen = data.clone(),
            Event::Output(_, data) => screen.push_str(data),
            _ => {}
        }
        screen.contains(wanted).then_some(())
    });
}

#[test]
fn session_survives_lost_connections() {
    let Some(Setup { proxy, config }) = setup() else { return };
    let (listener, events) = recorder(true);
    let client = Client::new(config, listener).unwrap();
    let start = Instant::now();
    client.connect();
    let fingerprint = events.until(WAIT, |e| match e {
        Event::HostKey(fingerprint) => Some(fingerprint.clone()),
        _ => None,
    });
    eprintln!("host key {fingerprint}");
    events.connected(WAIT);
    eprintln!("connected after {:?}", start.elapsed());

    client.create(SessionKind::Shell, "~".into(), None, 80, 24);
    let id = events.until(WAIT, |e| match e {
        Event::Opened(info) => Some(info.id),
        _ => None,
    });
    let own = OwnSession { client: client.clone(), id };
    events.snapshot(WAIT);
    client.submit(id, "echo first-$((40+2))".into(), false);
    wait_text(&events, "first-42", WAIT);

    let start = Instant::now();
    proxy.cut();
    events.reconnecting(Duration::from_secs(2));
    wait_text(&events, "first-42", RECOVERY);
    eprintln!("restored {:?} after the connection was cut", start.elapsed());

    let start = Instant::now();
    proxy.freeze();
    client.network_changed();
    events.reconnecting(RECOVERY);
    client.submit(id, "echo second-$((40+2))".into(), false);
    wait_text(&events, "second-42", RECOVERY.saturating_sub(start.elapsed()));
    eprintln!("restored {:?} after the network changed", start.elapsed());
    drop(own);
    events.until(WAIT, |e| matches!(e, Event::Sessions(list) if list.iter().all(|s| s.id != id)).then_some(()));
}

#[test]
fn refused_logins_are_reported() {
    let Some(Setup { config, .. }) = setup() else { return };
    let connect = |config: Config| {
        let (listener, events) = recorder(true);
        let client = Client::new(config, listener).unwrap();
        client.connect();
        events.failed()
    };
    let unknown_key = Auth::Key { private_key_pem: generate_ed25519("test".into()).unwrap().private_key_pem };
    assert_eq!(connect(Config { auth: unknown_key, ..config.clone() }).0, Failure::AuthFailed);
    let other_host = Config { host_key: Some("SHA256:other".into()), ..config };
    assert_eq!(connect(other_host).0, Failure::HostKeyMismatch);
}
