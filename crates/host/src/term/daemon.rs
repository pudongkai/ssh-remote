//! `sessiond`: the session table and the operations clients ask for.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use sshr_proto::crossbeam_channel::{unbounded, Receiver, Sender};
use sshr_proto::local_ipc::{self, Endpoint, LocalListener};
use sshr_proto::term::{ErrorCode, HistoryItem, SessionInfo, SessionKind, SessionState, MAX_RUNNING_SESSIONS};
use sshr_proto::TermMessage;

use super::connection::{self, Connection};
use super::history::History;
use super::outbox::Outbox;
use super::pty::end_groups;
use super::screen::clamp_size;
use super::session::{default_title, Event, Session};
use super::store::{surplus, Saved, Store};
use super::{dirs, lock, now_secs, Refusal};

/// Overrides the socket path; `sessions.json` lives next to the socket.
pub const SOCKET_ENV: &str = "SSHR_TERM_SOCKET";

/// Exit status of a shell that cannot find the command it was given.
const COMMAND_NOT_FOUND: i32 = 127;

/// Pause after a failed accept so a persistent error does not spin.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(100);

/// Programs may change their title many times a second; it is announced and
/// saved at most this often.
const TITLE_INTERVAL: Duration = Duration::from_millis(500);

const REAP_INTERVAL: Duration = Duration::from_secs(15);

/// `$SSHR_TERM_SOCKET`, else the per-user default.
pub fn endpoint() -> Result<Endpoint> {
    Endpoint::from_env_or(SOCKET_ENV, local_ipc::term_endpoint).context("session service endpoint")
}

/// Where the service records which executable it runs, next to the socket.
pub fn build_stamp_path(endpoint: &Endpoint) -> PathBuf {
    endpoint.path().with_extension("build")
}

/// Identifies an executable by version and path. A rebuilt copy of the same
/// version counts as the same, because replacing the service ends its sessions.
pub fn build_stamp(exe: &Path) -> String {
    format!("{}\n{}\n", env!("CARGO_PKG_VERSION"), exe.display())
}

fn write_build_stamp(endpoint: &Endpoint) -> io::Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    fs::write(build_stamp_path(endpoint), build_stamp(&exe))
}

/// Serves terminal sessions until SIGTERM or SIGINT.
pub fn run() -> Result<()> {
    let signals = block_stop_signals();
    let endpoint = endpoint()?;
    let mut listener = LocalListener::bind(&endpoint).with_context(|| format!("listen on {endpoint}"))?;
    let home = sshr_proto::paths::home_dir().context("home directory")?;
    let daemon = Daemon::new(home, Store::new(endpoint.path().with_file_name("sessions.json")));
    if let Err(e) = write_build_stamp(&endpoint) {
        tracing::warn!(error = %e, "cannot record service build");
    }
    tracing::info!(%endpoint, version = env!("CARGO_PKG_VERSION"), "session service listening");
    let stopping = daemon.clone();
    thread::spawn(move || {
        wait_for_signal(&signals);
        stopping.stop();
        std::process::exit(0);
    });
    let reaping = daemon.clone();
    thread::spawn(move || loop {
        thread::sleep(REAP_INTERVAL);
        reaping.connections().iter().for_each(|c| c.close_if_silent());
    });
    accept_loop(&daemon, &mut listener)
}

fn accept_loop(daemon: &Arc<Daemon>, listener: &mut LocalListener) -> Result<()> {
    let mut ids = 1u64..;
    loop {
        let result = listener.accept().and_then(|stream| connection::spawn(ids.next().unwrap_or(0), stream, daemon.clone()));
        if let Err(e) = result {
            tracing::warn!(error = %e, "connection not accepted");
            if e.kind() != io::ErrorKind::PermissionDenied {
                thread::sleep(ACCEPT_ERROR_PAUSE);
            }
        }
    }
}

/// Blocks the signals in this and all later threads, so that only
/// `wait_for_signal` receives them.
fn block_stop_signals() -> libc::sigset_t {
    // SAFETY: the set is initialized by sigemptyset before any other use.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    }
}

fn wait_for_signal(set: &libc::sigset_t) {
    let mut signal = 0;
    // SAFETY: valid set and out-pointer.
    unsafe { libc::sigwait(set, &mut signal) };
    tracing::info!(signal, "stopping");
}

pub struct Daemon {
    home: PathBuf,
    store: Store,
    sessions: Mutex<BTreeMap<u64, Arc<Session>>>,
    next_id: AtomicU64,
    /// Held while a session is started, so that limits are checked and a
    /// finished session is restarted only once.
    starting: Mutex<()>,
    connections: Mutex<Vec<Arc<Connection>>>,
    history: Mutex<History>,
    /// Held while the session list is saved, announced or sent, so that clients
    /// and the file see changes in the same order.
    publishing: Mutex<()>,
    stopping: AtomicBool,
    /// Sessions whose title changed.
    retitled: Sender<u64>,
}

/// Announces changed titles, several changes of one session at once.
fn publish_titles(daemon: &Weak<Daemon>, changes: &Receiver<u64>) {
    while let Ok(id) = changes.recv() {
        thread::sleep(TITLE_INTERVAL);
        let ids: BTreeSet<u64> = changes.try_iter().chain([id]).collect();
        let Some(daemon) = daemon.upgrade() else { return };
        ids.into_iter().filter_map(|id| daemon.session(id).ok()).for_each(|session| daemon.publish(&session));
    }
}

/// What a client asked `create` to start.
pub struct NewSession {
    pub kind: SessionKind,
    pub cwd: String,
    pub resume: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

impl Daemon {
    pub fn new(home: PathBuf, store: Store) -> Arc<Daemon> {
        let saved = store.load();
        tracing::info!(sessions = saved.sessions.len(), path = %store.path().display(), "session list loaded");
        let sessions = saved.sessions.into_iter().map(|info| (info.id, Session::new(info))).collect();
        let (retitled, changes) = unbounded();
        let daemon = Arc::new(Daemon {
            history: Mutex::new(History::new(&home)),
            home,
            store,
            sessions: Mutex::new(sessions),
            next_id: AtomicU64::new(saved.next_id),
            starting: Mutex::default(),
            connections: Mutex::default(),
            publishing: Mutex::default(),
            stopping: AtomicBool::new(false),
            retitled,
        });
        let weak = Arc::downgrade(&daemon);
        thread::spawn(move || publish_titles(&weak, &changes));
        daemon
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn add_connection(&self, connection: Arc<Connection>) {
        lock(&self.connections).push(connection);
    }

    pub fn remove_connection(&self, id: u64) {
        lock(&self.connections).retain(|c| c.id != id);
        self.all_sessions().iter().for_each(|s| s.detach(id));
    }

    fn connections(&self) -> Vec<Arc<Connection>> {
        lock(&self.connections).clone()
    }

    fn all_sessions(&self) -> Vec<Arc<Session>> {
        lock(&self.sessions).values().cloned().collect()
    }

    pub fn session(&self, id: u64) -> Result<Arc<Session>, Refusal> {
        let session = lock(&self.sessions).get(&id).cloned();
        session.ok_or_else(|| Refusal::new(ErrorCode::NoSuchSession, format!("会话 {id} 不存在，可能已经关闭")))
    }

    fn infos(&self) -> Vec<SessionInfo> {
        self.all_sessions().iter().map(|s| s.info()).collect()
    }

    /// Sends one client the session list, with titles brought up to date.
    pub fn send_list(&self, outbox: &Outbox) {
        for session in self.all_sessions() {
            let Some(claude_id) = session.needs_prompt() else { continue };
            if let Some(prompt) = lock(&self.history).prompt(&claude_id) {
                if session.set_prompt(prompt) {
                    self.publish(&session);
                }
            }
        }
        // Queued under the lock, or a change announced in between would reach
        // the client before a list that does not have it yet.
        let _publishing = lock(&self.publishing);
        outbox.push(TermMessage::Sessions(self.infos()));
    }

    pub fn list_history(&self) -> Vec<HistoryItem> {
        let running: BTreeMap<String, u64> = self
            .infos()
            .into_iter()
            .filter(|info| info.state == SessionState::Running)
            .filter_map(|info| Some((info.claude_session_id?, info.id)))
            .collect();
        let mut items = lock(&self.history).items().to_vec();
        for item in &mut items {
            item.active_session = running.get(&item.claude_session_id).copied();
        }
        items
    }

    pub fn list_dirs(&self, path: Option<String>) -> Result<TermMessage, Refusal> {
        let mut used: Vec<_> = self.infos().into_iter().map(|info| (info.last_active_at, info.cwd)).collect();
        used.extend(lock(&self.history).items().iter().map(|item| (item.updated_at, item.cwd.clone())));
        let recent = dirs::recent(used);
        let Some(path) = path else {
            return Ok(TermMessage::Dirs { recent, path: None, entries: Vec::new() });
        };
        let dir = dirs::resolve(&path, &self.home)?;
        let entries = dirs::subdirectories(&dir)?;
        Ok(TermMessage::Dirs { recent, path: Some(dir.to_string_lossy().into_owned()), entries })
    }

    /// Starts a new session; the caller subscribes to it.
    pub fn create(self: &Arc<Self>, new: NewSession, creator: &Arc<Outbox>) -> Result<Arc<Session>, Refusal> {
        let _starting = lock(&self.starting);
        let cwd = dirs::resolve(&new.cwd, &self.home)?.to_string_lossy().into_owned();
        self.check_resume(&new)?;
        let resume = new.resume.is_some();
        let claude_session_id = match new.kind {
            SessionKind::Claude => Some(new.resume.unwrap_or_else(|| uuid::Uuid::new_v4().to_string())),
            SessionKind::Shell => None,
        };
        let (cols, rows) = clamp_size(new.cols, new.rows);
        let now = now_secs();
        let session = Session::new(SessionInfo {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            kind: new.kind,
            title: default_title(new.kind, &cwd),
            cwd,
            claude_session_id,
            created_at: now,
            last_active_at: now,
            state: SessionState::Running,
            cols,
            rows,
        });
        self.check_capacity()?;
        lock(&self.sessions).insert(session.id, session.clone());
        if let Err(refusal) = self.start(&session, resume, true, creator) {
            lock(&self.sessions).remove(&session.id);
            return Err(refusal);
        }
        self.publish(&session);
        Ok(session)
    }

    fn check_resume(&self, new: &NewSession) -> Result<(), Refusal> {
        let refuse = |message: String| Err(Refusal::new(ErrorCode::InvalidRequest, message));
        let Some(claude_id) = &new.resume else { return Ok(()) };
        // The id becomes part of a shell command line.
        if new.kind != SessionKind::Claude || uuid::Uuid::parse_str(claude_id).is_err() {
            return refuse(format!("不能恢复会话 {claude_id}"));
        }
        let running = |info: &SessionInfo| info.state == SessionState::Running && info.claude_session_id.as_ref() == Some(claude_id);
        match self.infos().into_iter().find(running) {
            Some(info) => refuse(format!("这个 Claude 会话已经在会话 {} 里运行", info.id)),
            None => Ok(()),
        }
    }

    fn check_capacity(&self) -> Result<(), Refusal> {
        let running = self.infos().iter().filter(|info| info.state == SessionState::Running).count();
        if running >= MAX_RUNNING_SESSIONS {
            let message = format!("同时运行的会话最多 {MAX_RUNNING_SESSIONS} 个，请先关闭一些");
            return Err(Refusal::new(ErrorCode::TooManySessions, message));
        }
        Ok(())
    }

    /// Runs a finished session again under the same id.
    pub fn restart(self: &Arc<Self>, id: u64, requester: &Arc<Outbox>) -> Result<Arc<Session>, Refusal> {
        let _starting = lock(&self.starting);
        let session = self.session(id)?;
        let info = session.info();
        if info.state == SessionState::Running {
            return Err(Refusal::new(ErrorCode::InvalidRequest, "会话正在运行，不需要恢复"));
        }
        dirs::resolve(&info.cwd, &self.home)?;
        // Claude refuses to resume a session in which nothing was asked.
        let resume = info.claude_session_id.as_ref().is_some_and(|id| !lock(&self.history).never_used(id));
        self.check_resume(&NewSession {
            kind: info.kind,
            cwd: info.cwd,
            resume: info.claude_session_id,
            cols: info.cols,
            rows: info.rows,
        })?;
        self.check_capacity()?;
        self.start(&session, resume, false, requester)?;
        self.publish(&session);
        Ok(session)
    }

    fn start(self: &Arc<Self>, session: &Arc<Session>, resume: bool, fresh: bool, requester: &Arc<Outbox>) -> Result<(), Refusal> {
        let daemon = self.clone();
        let requester: Weak<Outbox> = Arc::downgrade(requester);
        let weak = Arc::downgrade(session);
        let notify = move |event| {
            let Some(session) = weak.upgrade() else { return };
            match event {
                Event::TitleChanged => drop(daemon.retitled.send(session.id)),
                Event::Exited { code } => daemon.program_ended(&session, code, fresh, &requester),
            }
        };
        session.start(resume, notify).map_err(|e| {
            tracing::error!(id = session.id, error = format!("{e:#}"), "cannot start session");
            Refusal::new(ErrorCode::Io, format!("会话启动失败：{e:#}"))
        })
    }

    fn program_ended(&self, session: &Arc<Session>, code: i32, fresh: bool, requester: &Weak<Outbox>) {
        let info = session.info();
        if info.kind == SessionKind::Claude && code == COMMAND_NOT_FOUND {
            tracing::warn!(id = session.id, cwd = info.cwd, "claude not found");
            if let Some(outbox) = requester.upgrade() {
                let message = "被控端找不到 claude 命令，请先在被控端的终端里确认能运行 claude";
                outbox.push(Refusal::new(ErrorCode::ClaudeNotFound, message).into_message());
            }
            if fresh {
                self.remove(session.id);
                return;
            }
        }
        self.publish(session);
    }

    /// Ends a session and takes it off the list.
    pub fn close(&self, id: u64) -> Result<(), Refusal> {
        self.session(id)?;
        self.remove(id);
        Ok(())
    }

    fn remove(&self, id: u64) {
        let _publishing = lock(&self.publishing);
        let removed = lock(&self.sessions).remove(&id);
        if let Some(session) = removed {
            session.close();
            tracing::info!(id, "session removed");
            self.broadcast(&TermMessage::Removed { id });
            self.save();
        }
    }

    /// Announces a session's current state and saves the list.
    pub fn publish(&self, session: &Arc<Session>) {
        let _publishing = lock(&self.publishing);
        if self.stopping.load(Ordering::SeqCst) || !self.is_listed(session) {
            return;
        }
        self.broadcast(&TermMessage::SessionChanged(session.info()));
        for id in surplus(&self.infos()) {
            // It may have been restarted in the meantime.
            if !self.session(id).is_ok_and(|s| s.close_if_finished()) {
                continue;
            }
            lock(&self.sessions).remove(&id);
            self.broadcast(&TermMessage::Removed { id });
        }
        self.save();
    }

    /// Announces a new terminal size, which is not worth saving.
    pub fn announce_size(&self, session: &Session) {
        let _publishing = lock(&self.publishing);
        if self.is_listed(session) {
            self.broadcast(&TermMessage::SessionChanged(session.info()));
        }
    }

    /// Whether the session has not been removed. Clients would take a change
    /// announced after `Removed` for a new session.
    fn is_listed(&self, session: &Session) -> bool {
        lock(&self.sessions).contains_key(&session.id)
    }

    fn broadcast(&self, msg: &TermMessage) {
        self.connections().iter().filter(|c| c.is_ready()).for_each(|c| c.outbox.push(msg.clone()));
    }

    fn save(&self) {
        let saved = Saved { next_id: self.next_id.load(Ordering::Relaxed), sessions: self.infos() };
        if let Err(e) = self.store.save(&saved) {
            tracing::error!(error = format!("{e:#}"), "cannot save the session list");
        }
    }

    /// Saves the list with the running sessions still marked as such, then
    /// lets their programs finish. Claude Code saves its conversation on hangup.
    fn stop(&self) {
        {
            let _publishing = lock(&self.publishing);
            self.stopping.store(true, Ordering::SeqCst);
            self.save();
        }
        // The shell may be gone long before the program it ran.
        end_groups(self.all_sessions().iter().flat_map(|s| s.hang_up()).collect());
    }
}
