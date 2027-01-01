//! Clients that watch Claude sessions running elsewhere. One thread checks
//! for changes while there are any. File system notifications would not do:
//! a killed process leaves its registration as it is.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use sshr_proto::term::{ErrorCode, ExternalProcess, ExternalSession};

use super::daemon::Daemon;
use super::external::Registration;
use super::outbox::Outbox;
use super::progress::Follower;
use super::{lock, Refusal};

const INTERVAL: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Watch {
    /// Held during a whole check. Everything is sent from there, so clients
    /// never get an older state after a newer one.
    state: Mutex<State>,
    requested: Condvar,
}

#[derive(Default)]
struct State {
    /// By connection.
    viewers: BTreeMap<u64, Viewer>,
    running: bool,
    /// First questions of listed sessions, which do not change.
    prompts: HashMap<String, String>,
}

struct Viewer {
    outbox: Arc<Outbox>,
    list: Option<Listing>,
    progress: Option<Follower>,
}

/// The list as last sent to a client that wants it.
#[derive(Default)]
struct Listing {
    sent: Option<Vec<ExternalSession>>,
}

impl Watch {
    /// Sends the connection the list now and whenever it changes.
    pub fn watch_list(&self, daemon: &Arc<Daemon>, connection: u64, outbox: &Arc<Outbox>) -> Result<(), Refusal> {
        self.request(daemon, connection, outbox, |viewer| viewer.list = Some(Listing::default()))
    }

    /// Sends the connection the progress of `process` instead of what it
    /// watched before.
    pub fn open_progress(
        &self,
        daemon: &Arc<Daemon>,
        connection: u64,
        outbox: &Arc<Outbox>,
        process: ExternalProcess,
    ) -> Result<(), Refusal> {
        self.request(daemon, connection, outbox, |viewer| {
            viewer.outbox.forget_progress();
            viewer.progress = Some(Follower::new(process));
        })
    }

    pub fn close_progress(&self, connection: u64) {
        if let Some(viewer) = lock(&self.state).viewers.get_mut(&connection) {
            viewer.outbox.forget_progress();
            viewer.progress = None;
        }
    }

    pub fn remove(&self, connection: u64) {
        lock(&self.state).viewers.remove(&connection);
    }

    fn request(
        &self,
        daemon: &Arc<Daemon>,
        connection: u64,
        outbox: &Arc<Outbox>,
        change: impl FnOnce(&mut Viewer),
    ) -> Result<(), Refusal> {
        let mut state = lock(&self.state);
        let viewer = state.viewers.entry(connection);
        change(viewer.or_insert_with(|| Viewer { outbox: outbox.clone(), list: None, progress: None }));
        self.requested.notify_all();
        if !state.running {
            let daemon = daemon.clone();
            thread::Builder::new()
                .name("term-watch".into())
                .spawn(move || daemon.watch().run(&daemon))
                .map_err(|e| Refusal::new(ErrorCode::Io, format!("不能查看其他位置的会话：{e}")))?;
            state.running = true;
        }
        Ok(())
    }

    /// Checks until nobody watches any more.
    fn run(&self, daemon: &Daemon) {
        tracing::debug!("watching Claude sessions elsewhere");
        let mut state = lock(&self.state);
        loop {
            state.viewers.retain(|_, viewer| viewer.list.is_some() || viewer.progress.is_some());
            if state.viewers.is_empty() {
                state.running = false;
                return;
            }
            state.check(daemon);
            state = self.requested.wait_timeout(state, INTERVAL).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

impl State {
    fn check(&mut self, daemon: &Daemon) {
        let registrations = daemon.registrations();
        if self.viewers.values().any(|viewer| viewer.list.is_some()) {
            self.send_lists(daemon, &registrations);
        }
        for viewer in self.viewers.values_mut() {
            viewer.send_progress(daemon, &registrations);
        }
    }

    fn send_lists(&mut self, daemon: &Daemon, registrations: &[Registration]) {
        let prompts = &mut self.prompts;
        prompts.retain(|id, _| registrations.iter().any(|r| r.session_id == *id));
        let list = daemon.external_sessions(registrations, |id| {
            if !prompts.contains_key(id) {
                prompts.insert(id.to_string(), daemon.prompt(id)?);
            }
            prompts.get(id).cloned()
        });
        for viewer in self.viewers.values_mut() {
            let Some(listing) = &mut viewer.list else { continue };
            if listing.sent.as_ref() != Some(&list) {
                viewer.outbox.push_external(list.clone());
                listing.sent = Some(list.clone());
            }
        }
    }
}

impl Viewer {
    fn send_progress(&mut self, daemon: &Daemon, registrations: &[Registration]) {
        let Some(follower) = &mut self.progress else { return };
        // A client that reads slowly must not pile up messages.
        if self.outbox.has_progress() {
            return;
        }
        let registration = registrations.iter().find(|r| r.process == follower.process() && r.owner.is_none());
        let session_id = registration.map(|r| r.session_id.as_str());
        follower.step(session_id, |id| daemon.conversation(id)).into_iter().for_each(|msg| self.outbox.push(msg));
        if follower.has_ended() {
            self.progress = None;
        }
    }
}
