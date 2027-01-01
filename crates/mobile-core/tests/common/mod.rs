//! Helpers of the integration tests: a listener that records what it is told,
//! a TCP proxy that breaks connections, and a host.
#![allow(dead_code)] // Each test binary uses only some of them.

pub mod host;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sshr_mobile_core::{
    Client, ConnectionState, ErrorCode, ExternalInfo, HistoryItem, Listener, ProgressUpdate, SessionInfo,
};

pub const WAIT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    State(ConnectionState),
    Sessions(Vec<SessionInfo>),
    History(Vec<HistoryItem>),
    External(Vec<ExternalInfo>),
    Progress(ProgressUpdate),
    TakeOverFailed(String, String),
    Dirs(Vec<String>, Option<String>, Vec<String>),
    Opened(SessionInfo),
    Snapshot(u64, String),
    Output(u64, String),
    Unsent(u64, String, bool),
    Error(ErrorCode, String),
    HostKey(String),
}

type Hook = Box<dyn Fn(&Event, &Client) + Send + Sync>;

pub struct Recorder {
    events: Mutex<Sender<Event>>,
    accept_host_key: bool,
    hook: Hook,
    /// Passed to `hook`, which is not called without it.
    pub client: Mutex<Option<Arc<Client>>>,
    /// Drop `client` when told about output.
    pub release_on_output: AtomicBool,
}

impl Recorder {
    fn record(&self, event: Event) {
        let client = self.client.lock().unwrap().clone();
        if let Some(client) = client {
            (self.hook)(&event, &client);
        }
        if matches!(event, Event::Output(..)) && self.release_on_output.load(Ordering::Relaxed) {
            self.client.lock().unwrap().take();
        }
        let _ = self.events.lock().unwrap().send(event);
    }
}

fn text(data: Vec<u8>) -> String {
    String::from_utf8_lossy(&data).into_owned()
}

impl Listener for Recorder {
    fn on_state(&self, state: ConnectionState) {
        self.record(Event::State(state));
    }
    fn on_sessions(&self, sessions: Vec<SessionInfo>) {
        self.record(Event::Sessions(sessions));
    }
    fn on_history(&self, items: Vec<HistoryItem>) {
        self.record(Event::History(items));
    }
    fn on_external(&self, sessions: Vec<ExternalInfo>) {
        self.record(Event::External(sessions));
    }
    fn on_progress(&self, update: ProgressUpdate) {
        self.record(Event::Progress(update));
    }
    fn on_take_over_failed(&self, claude_session_id: String, message: String) {
        self.record(Event::TakeOverFailed(claude_session_id, message));
    }
    fn on_dirs(&self, recent: Vec<String>, path: Option<String>, entries: Vec<String>) {
        self.record(Event::Dirs(recent, path, entries));
    }
    fn on_opened(&self, session: SessionInfo) {
        self.record(Event::Opened(session));
    }
    fn on_snapshot(&self, id: u64, data: Vec<u8>) {
        self.record(Event::Snapshot(id, text(data)));
    }
    fn on_output(&self, id: u64, data: Vec<u8>) {
        self.record(Event::Output(id, text(data)));
    }
    fn on_unsent(&self, id: u64, text: String, maybe_sent: bool) {
        self.record(Event::Unsent(id, text, maybe_sent));
    }
    fn on_error(&self, code: ErrorCode, message: String) {
        self.record(Event::Error(code, message));
    }
    fn on_host_key(&self, fingerprint: String) -> bool {
        self.record(Event::HostKey(fingerprint));
        self.accept_host_key
    }
}

pub struct Events(Receiver<Event>);

/// A listener with this answer to unknown host keys, and what it is told.
pub fn recorder(accept_host_key: bool) -> (Arc<Recorder>, Events) {
    recorder_with(accept_host_key, Box::new(|_, _| {}))
}

/// A listener that also calls `hook` with `Recorder::client`.
pub fn hooked(hook: impl Fn(&Event, &Client) + Send + Sync + 'static) -> (Arc<Recorder>, Events) {
    recorder_with(true, Box::new(hook))
}

fn recorder_with(accept_host_key: bool, hook: Hook) -> (Arc<Recorder>, Events) {
    let (tx, rx) = channel();
    let (client, release_on_output) = (Mutex::default(), AtomicBool::new(false));
    (Arc::new(Recorder { events: Mutex::new(tx), accept_host_key, hook, client, release_on_output }), Events(rx))
}

impl Events {
    /// Skips events until `pick` returns something.
    #[track_caller]
    pub fn until<T>(&self, within: Duration, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        let deadline = Instant::now() + within;
        let mut seen = Vec::new();
        loop {
            match self.0.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) => match pick(&event) {
                    Some(value) => return value,
                    None => seen.push(event),
                },
                Err(e) => panic!("{e} after {within:?}; seen: {seen:#?}"),
            }
        }
    }

    #[track_caller]
    pub fn connected(&self, within: Duration) {
        self.until(within, |e| matches!(e, Event::State(ConnectionState::Connected { .. })).then_some(()));
    }

    #[track_caller]
    pub fn reconnecting(&self, within: Duration) -> String {
        self.until(within, |e| match e {
            Event::State(ConnectionState::Reconnecting { reason }) => Some(reason.clone()),
            _ => None,
        })
    }

    #[track_caller]
    pub fn failed(&self) -> (sshr_mobile_core::Failure, String) {
        self.until(WAIT, |e| match e {
            Event::State(ConnectionState::Failed { failure, reason }) => Some((*failure, reason.clone())),
            _ => None,
        })
    }

    #[track_caller]
    pub fn snapshot(&self, within: Duration) -> (u64, String) {
        self.until(within, |e| match e {
            Event::Snapshot(id, data) => Some((*id, data.clone())),
            _ => None,
        })
    }

    /// Everything recorded so far.
    pub fn drain(&self) -> Vec<Event> {
        self.0.try_iter().collect()
    }
}

struct Pair {
    client: TcpStream,
    server: TcpStream,
    frozen: Arc<AtomicBool>,
}

/// Forwards connections to `target`.
pub struct Proxy {
    pub port: u16,
    pairs: Arc<Mutex<Vec<Pair>>>,
    freeze_new: Arc<AtomicBool>,
}

impl Proxy {
    pub fn start(target: String) -> Proxy {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let proxy = Proxy { port, pairs: Arc::default(), freeze_new: Arc::default() };
        let (pairs, freeze_new) = (proxy.pairs.clone(), proxy.freeze_new.clone());
        thread::spawn(move || {
            for client in listener.incoming().map_while(Result::ok) {
                let server = TcpStream::connect(&target).unwrap();
                let frozen = Arc::new(AtomicBool::new(freeze_new.load(Ordering::Relaxed)));
                copy(&client, &server, &frozen);
                copy(&server, &client, &frozen);
                pairs.lock().unwrap().push(Pair { client, server, frozen });
            }
        });
        proxy
    }

    /// Closes all connections.
    pub fn cut(&self) {
        for pair in self.pairs.lock().unwrap().drain(..) {
            let _ = pair.client.shutdown(Shutdown::Both);
            let _ = pair.server.shutdown(Shutdown::Both);
        }
    }

    /// Lets nothing through any more on the existing connections, like a
    /// network that was left.
    pub fn freeze(&self) {
        self.pairs.lock().unwrap().iter().for_each(|p| p.frozen.store(true, Ordering::Relaxed));
    }

    /// Whether new connections let nothing through.
    pub fn freeze_new(&self, freeze: bool) {
        self.freeze_new.store(freeze, Ordering::Relaxed);
    }

    /// Connections accepted since the last `cut`.
    pub fn connections(&self) -> usize {
        self.pairs.lock().unwrap().len()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.cut();
    }
}

fn copy(from: &TcpStream, to: &TcpStream, frozen: &Arc<AtomicBool>) {
    let (mut from, mut to, frozen) = (from.try_clone().unwrap(), to.try_clone().unwrap(), frozen.clone());
    thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            if !frozen.load(Ordering::Relaxed) && to.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Both);
    });
}
