//! State of a `Client` and the exchange of messages on one connection.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use sshr_proto::term::client::{accept_hello, paste, Ended, Subscriptions};
use sshr_proto::term::{ClientKind, SessionInfo, SessionState, TermHello, MAX_INPUT_LEN, TERM_PING_INTERVAL};
use sshr_proto::{TermMessage, IDLE_TIMEOUT};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio::time::{interval_at, sleep_until, Instant, MissedTickBehavior};

use crate::keys::parse_private_key;
use crate::ssh::{Credentials, Incoming, Link, Outgoing, Target};
use crate::{reconnect, Auth, ClientError, Config, ConnectionState, Listener, UnsentText};

/// How long a connection or an attempt gets to prove itself after the
/// network changed.
pub(crate) const NETWORK_GRACE: Duration = Duration::from_secs(3);

/// Data that arrives sooner after a network change may have been sent before.
const SETTLE: Duration = Duration::from_millis(500);

const fn client_kind() -> ClientKind {
    if cfg!(target_os = "ios") {
        ClientKind::Ios
    } else {
        ClientKind::Android
    }
}

/// Text from the input box that waits until its session is reachable.
struct Queued {
    id: u64,
    text: String,
    bracketed: bool,
}

/// Text that was sent; the answer to a `Ping` sent after it shows that it
/// arrived.
struct Unconfirmed {
    ping: u64,
    id: u64,
    text: String,
}

#[derive(Default)]
struct State {
    /// Number of the current run; results of earlier ones are ignored.
    run: u64,
    task: Option<AbortHandle>,
    network: watch::Sender<()>,
    /// Confirmed fingerprint.
    host_key: Option<String>,
    /// Present while connected.
    outgoing: Option<UnboundedSender<TermMessage>>,
    subscriptions: Subscriptions,
    sessions: Vec<SessionInfo>,
    /// Sessions whose snapshot arrived over the current connection.
    live: BTreeSet<u64>,
    queued: Vec<Queued>,
    unconfirmed: Vec<Unconfirmed>,
    /// `seq` of the last `Ping`.
    ping: u64,
    /// The network changed, and the connection has not proved itself yet.
    doubtful: bool,
}

impl State {
    fn running(&self, id: u64) -> bool {
        self.sessions.iter().any(|s| s.id == id && s.state == SessionState::Running)
    }

    fn send(&self, msg: TermMessage) -> bool {
        self.outgoing.as_ref().is_some_and(|outgoing| outgoing.send(msg).is_ok())
    }

    fn input(&self, id: u64, data: &[u8]) -> bool {
        self.live.contains(&id)
            && self.running(id)
            && data.chunks(MAX_INPUT_LEN).all(|part| self.send(TermMessage::Input { id, data: part.to_vec() }))
    }

    /// Works from the start of a connection, when `outgoing` is not set yet.
    fn send_ping(&mut self, outgoing: &UnboundedSender<TermMessage>) -> u64 {
        self.ping += 1;
        let _ = outgoing.send(TermMessage::Ping { seq: self.ping });
        self.ping
    }

    /// Types the text, or keeps it for later.
    fn deliver(&mut self, item: Queued) {
        let outgoing = self.outgoing.clone().filter(|_| !self.doubtful && self.live.contains(&item.id));
        let Some(outgoing) = outgoing else {
            self.queued.push(item);
            return;
        };
        self.input(item.id, &paste(&item.text, item.bracketed));
        self.input(item.id, b"\r");
        let ping = self.send_ping(&outgoing);
        self.unconfirmed.push(Unconfirmed { ping, id: item.id, text: item.text });
    }

    /// Types queued text for the sessions that can be reached now.
    fn deliver_queued(&mut self) {
        for item in std::mem::take(&mut self.queued) {
            self.deliver(item);
        }
    }

    /// Handles the answer to a `Ping`.
    fn confirm(&mut self, seq: u64) {
        self.unconfirmed.retain(|sent| sent.ping > seq);
    }

    /// The connection has passed the check after a network change.
    fn trust_connection(&mut self) {
        self.doubtful = false;
        self.deliver_queued();
    }

    /// Stops following a session and returns the text that waited for it.
    fn detach(&mut self, id: u64) -> Vec<String> {
        self.live.remove(&id);
        let (returned, waiting) = std::mem::take(&mut self.queued).into_iter().partition(|q| q.id == id);
        self.queued = waiting;
        Vec::into_iter(returned).map(|q| q.text).collect()
    }

    /// Removes the first queued text whose session is not running any more.
    fn take_undeliverable(&mut self) -> Option<UnsentText> {
        let index = self.queued.iter().position(|q| !self.running(q.id))?;
        let Queued { id, text, .. } = self.queued.remove(index);
        Some(UnsentText { id, text })
    }

    /// Removes the first text that was sent and is not confirmed.
    fn take_unconfirmed(&mut self) -> Option<UnsentText> {
        (!self.unconfirmed.is_empty()).then(|| {
            let Unconfirmed { id, text, .. } = self.unconfirmed.remove(0);
            UnsentText { id, text }
        })
    }

    fn disconnected(&mut self) {
        self.outgoing = None;
        self.live.clear();
        self.doubtful = false;
    }
}

/// Applies what `msg` says about a single session to `list`.
fn apply_change(list: &mut Vec<SessionInfo>, msg: &TermMessage) {
    match msg {
        TermMessage::SessionChanged(info) | TermMessage::Created(info) => {
            match list.iter_mut().find(|s| s.id == info.id) {
                Some(known) => *known = info.clone(),
                None => list.push(info.clone()),
            }
        }
        TermMessage::Removed { id } => list.retain(|s| s.id != *id),
        _ => {}
    }
}

pub(crate) struct Shared {
    pub target: Target,
    device_name: String,
    listener: Arc<dyn Listener>,
    state: Mutex<State>,
}

impl Shared {
    pub fn new(config: Config, listener: Arc<dyn Listener>) -> Result<Arc<Shared>, ClientError> {
        let credentials = match config.auth {
            Auth::Key { private_key_pem } => Credentials::Key(parse_private_key(&private_key_pem)?),
            Auth::Password { password } => Credentials::Password(password),
        };
        let target = Target { host: config.host, port: config.port, user: config.user, credentials };
        let state = Mutex::new(State { host_key: config.host_key, ..State::default() });
        Ok(Arc::new(Shared { target, device_name: config.device_name, listener, state }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn start(self: &Arc<Self>, runtime: &Handle) {
        // Logged without the lock: the app's log sink may be slow.
        tracing::info!(host = self.target.host, port = self.target.port, user = self.target.user, "connect");
        let mut state = self.state();
        if state.task.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        state.run += 1;
        let run = Run { shared: self.clone(), id: state.run };
        let network = state.network.subscribe();
        state.task = Some(runtime.spawn(reconnect::supervise(run, network)).abort_handle());
    }

    pub fn stop(&self) -> Vec<UnsentText> {
        tracing::info!(host = self.target.host, "disconnect");
        let mut state = self.state();
        state.run += 1;
        if let Some(task) = state.task.take() {
            task.abort();
        }
        state.disconnected();
        let mut returned: Vec<_> = std::iter::from_fn(|| state.take_unconfirmed()).collect();
        returned.extend(std::iter::from_fn(|| state.take_undeliverable()));
        returned
    }

    pub fn network_changed(&self) {
        tracing::info!(host = self.target.host, "network changed");
        self.state().network.send_replace(());
    }

    pub fn request(&self, msg: TermMessage) -> bool {
        let request = format!("{msg:?}");
        let sent = {
            let mut state = self.state();
            state.subscriptions.on_request(&msg);
            state.send(msg)
        };
        tracing::info!(request, sent, "request");
        sent
    }

    pub fn detach(&self, id: u64) -> Vec<String> {
        self.request(TermMessage::Detach { id });
        self.state().detach(id)
    }

    pub fn input(&self, id: u64, data: &[u8]) -> bool {
        self.state().input(id, data)
    }

    pub fn submit(&self, id: u64, text: String, bracketed: bool) -> bool {
        let (bytes, item) = (text.len(), Queued { id, text, bracketed });
        let running = {
            let mut state = self.state();
            let running = state.running(id);
            if running && state.queued.iter().any(|q| q.id == id) {
                // Stays behind the text that already waits.
                state.queued.push(item);
            } else if running {
                state.deliver(item);
            }
            running
        };
        tracing::info!(id, bytes, running, "text submitted");
        running
    }
}

/// The work between one `connect` and the matching `disconnect`.
pub(crate) struct Run {
    pub shared: Arc<Shared>,
    id: u64,
}

/// How the exchange on a connection ended.
pub(crate) struct TalkEnd {
    pub ended: Ended,
    /// The connection did not survive a change of the network.
    pub network_changed: bool,
}

impl From<Ended> for TalkEnd {
    fn from(ended: Ended) -> TalkEnd {
        TalkEnd { ended, network_changed: false }
    }
}

/// Progress of one connection.
enum Phase {
    /// Waiting for the reply to `Hello`.
    Greeting,
    /// Waiting for the session list, after which sessions are attached again.
    /// Holds what arrives before it: the app takes every list it is told
    /// about for the complete one.
    Listing(Vec<TermMessage>),
    Ready,
}

/// A `Ping` that must be answered after the network changed.
struct Probe {
    seq: u64,
    sent: Instant,
}

impl Run {
    /// Runs `change` unless the run was stopped meanwhile.
    fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> Option<T> {
        let mut state = self.shared.state();
        (state.run == self.id).then(|| change(&mut state))
    }

    /// Calls the listener unless the run was stopped. No lock is held, so the
    /// listener may call the client.
    fn tell(&self, call: impl FnOnce(&dyn Listener)) {
        if self.update(|_| ()).is_some() {
            call(&*self.shared.listener);
        }
    }

    /// Hands text back one at a time. The rest stays in the state, where
    /// `stop` finds it if the app leaves meanwhile. What was taken out is
    /// reported in any case, because nobody else has it any more.
    fn hand_back(&self, take: fn(&mut State) -> Option<UnsentText>, maybe_sent: bool) {
        while let Some(UnsentText { id, text }) = self.update(take).flatten() {
            self.shared.listener.on_unsent(id, text, maybe_sent);
        }
    }

    pub fn report(&self, state: ConnectionState) {
        self.tell(|l| l.on_state(state));
    }

    /// Ends the run. The listener may already connect again when it is told.
    pub fn fail(self, ended: Ended) {
        self.update(|state| state.task = None);
        self.report(ConnectionState::Failed { failure: ended.failure, reason: ended.message });
    }

    pub fn host_key(&self) -> Option<String> {
        self.shared.state().host_key.clone()
    }

    /// Asks the user about an unknown host and remembers it if they agree.
    pub async fn confirm_host_key(&self, fingerprint: String) -> bool {
        let (listener, asked) = (self.shared.listener.clone(), fingerprint.clone());
        // The answer can take as long as the user likes.
        let answer = tokio::task::spawn_blocking(move || listener.on_host_key(asked)).await;
        let accepted = answer.unwrap_or(false);
        tracing::info!(fingerprint, accepted, "unknown host key");
        if accepted {
            self.update(|state| state.host_key = Some(fingerprint));
        }
        accepted
    }

    /// Exchanges messages until the connection ends.
    pub async fn talk(&self, mut link: Link, network: &mut watch::Receiver<()>) -> TalkEnd {
        let (tx, rx) = unbounded_channel();
        let hello = TermHello::new(self.shared.device_name.clone(), client_kind());
        let _ = tx.send(TermMessage::Hello(hello));
        let end = tokio::select! {
            end = self.read(&mut link.incoming, &tx, network) => end,
            ended = write(&link.outgoing, rx) => ended.into(),
        };
        self.update(State::disconnected);
        self.hand_back(State::take_unconfirmed, true);
        end
    }

    async fn read(
        &self,
        incoming: &mut Incoming,
        outgoing: &UnboundedSender<TermMessage>,
        network: &mut watch::Receiver<()>,
    ) -> TalkEnd {
        let mut phase = Phase::Greeting;
        let mut last_data = Instant::now();
        let mut ping = interval_at(last_data + TERM_PING_INTERVAL, TERM_PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut probe: Option<Probe> = None;
        loop {
            let silent_until = last_data + IDLE_TIMEOUT;
            let deadline = probe.as_ref().map_or(silent_until, |p| silent_until.min(p.sent + NETWORK_GRACE));
            tokio::select! {
                // Data that is already here counts before a deadline that
                // passed while the listener was busy. The first branch is
                // rarely ready, so it does not hold up the others.
                biased;
                _ = ping.tick() => {
                    self.update(|state| state.send_ping(outgoing));
                }
                open = incoming.receive() => {
                    if !open {
                        return Ended::disconnected("连接已断开").into();
                    }
                    let arrived = Instant::now();
                    let handled = self.handle_messages(incoming, &mut phase, outgoing);
                    // Nothing is sent or received while the listener is busy,
                    // so that time does not count against the host.
                    last_data = Instant::now();
                    if let Some(p) = &mut probe {
                        p.sent += last_data - arrived;
                    }
                    match handled {
                        Ok(pong) if probe.as_ref().is_some_and(|p| pong >= p.seq) => {
                            probe = None;
                            self.update(State::trust_connection);
                        }
                        Ok(_) => {}
                        Err(ended) => return ended.into(),
                    }
                }
                _ = network.changed() => {
                    // Another change must not put off the decision.
                    let sent = probe.map_or_else(Instant::now, |p| p.sent);
                    let seq = self.update(|state| {
                        state.doubtful = true;
                        state.send_ping(outgoing)
                    });
                    probe = Some(Probe { seq: seq.unwrap_or(0), sent });
                }
                () = sleep_until(deadline) => match probe {
                    // A large message is on its way ahead of the answer.
                    Some(p) if last_data > p.sent + SETTLE => {
                        probe = None;
                        self.update(State::trust_connection);
                    }
                    Some(_) => return TalkEnd { ended: Ended::disconnected("网络已切换"), network_changed: true },
                    None => return Ended::disconnected("网络没有响应").into(),
                },
            }
        }
    }

    /// Handles all messages that arrived completely. Returns the highest
    /// `Pong` among them, or 0.
    fn handle_messages(
        &self,
        incoming: &mut Incoming,
        phase: &mut Phase,
        outgoing: &UnboundedSender<TermMessage>,
    ) -> Result<u64, Ended> {
        let mut pong = 0;
        while let Some(msg) = incoming.next_message().map_err(|e| Ended::disconnected(format!("连接已断开：{e}")))? {
            match (&mut *phase, msg) {
                (Phase::Greeting, msg) => {
                    let ack = accept_hello(msg)?;
                    tracing::info!(host_version = ack.host_version, "session service connected");
                    *phase = Phase::Listing(Vec::new());
                    self.update(|state| state.outgoing = Some(outgoing.clone()));
                    let (host_version, home_dir, user) = (ack.host_version, ack.home_dir, ack.user);
                    self.report(ConnectionState::Connected { host_version, home_dir, user });
                    let _ = outgoing.send(TermMessage::ListSessions);
                }
                (_, TermMessage::Pong { seq }) => {
                    pong = pong.max(seq);
                    self.update(|state| state.confirm(seq));
                }
                (Phase::Listing(held), TermMessage::Sessions(list)) => {
                    let held = std::mem::take(held);
                    *phase = Phase::Ready;
                    self.receive_first_list(list, held);
                }
                (Phase::Listing(held), msg) => held.push(msg),
                (_, msg) => self.receive(msg),
            }
        }
        Ok(pong)
    }

    /// Attaches the followed sessions again and reports the first list of a
    /// connection, then handles the messages held until now.
    fn receive_first_list(&self, mut list: Vec<SessionInfo>, held: Vec<TermMessage>) {
        // The list may be older than a change that was sent ahead of it. Where
        // the list is newer, the host announces the newer state as well.
        held.iter().for_each(|msg| apply_change(&mut list, msg));
        self.update(|state| {
            for attach in state.subscriptions.reattach(&list) {
                state.send(attach);
            }
        });
        self.change_sessions(|state| state.sessions = list);
        for msg in held {
            match msg {
                // Applied above. Later changes may have replaced it.
                TermMessage::SessionChanged(_) => {}
                TermMessage::Created(info) => self.opened(info),
                msg => self.receive(msg),
            }
        }
    }

    /// The host has subscribed this client to a session it started.
    fn opened(&self, info: SessionInfo) {
        self.update(|state| state.subscriptions.on_message(&TermMessage::Created(info.clone())));
        self.tell(|l| l.on_opened(info));
    }

    fn receive(&self, msg: TermMessage) {
        match msg {
            TermMessage::Sessions(list) => self.change_sessions(|state| state.sessions = list),
            TermMessage::SessionChanged(_) | TermMessage::Removed { .. } => {
                self.change_sessions(|state| {
                    state.subscriptions.on_message(&msg);
                    apply_change(&mut state.sessions, &msg);
                });
            }
            TermMessage::Created(ref info) => {
                self.change_sessions(|state| apply_change(&mut state.sessions, &msg));
                self.opened(info.clone());
            }
            TermMessage::Snapshot { id, data } => {
                self.update(|state| state.live.insert(id));
                self.tell(|l| l.on_snapshot(id, data));
                self.update(|state| state.deliver_queued());
            }
            TermMessage::Output { id, data } => self.tell(|l| l.on_output(id, data)),
            TermMessage::History(items) => self.tell(|l| l.on_history(items)),
            TermMessage::Dirs { recent, path, entries } => self.tell(|l| l.on_dirs(recent, path, entries)),
            TermMessage::Error { code, message } => {
                tracing::warn!(?code, message, "the host refused a request");
                self.tell(|l| l.on_error(code, message));
            }
            _ => {}
        }
    }

    /// Changes the session list, reports it, and hands back queued text that
    /// has lost its session.
    fn change_sessions(&self, change: impl FnOnce(&mut State)) {
        let changed = self.update(|state| {
            change(state);
            state.sessions.clone()
        });
        let Some(sessions) = changed else { return };
        self.tell(|l| l.on_sessions(sessions));
        self.hand_back(State::take_undeliverable, false);
    }
}

/// Sends messages until that fails.
async fn write(outgoing: &Outgoing, mut messages: UnboundedReceiver<TermMessage>) -> Ended {
    while let Some(msg) = messages.recv().await {
        if let Err(ended) = outgoing.send(&msg).await {
            return ended;
        }
    }
    Ended::disconnected("连接已断开")
}
