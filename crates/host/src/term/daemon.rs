//! `sessiond`: the session table and the operations clients ask for.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sshr_proto::crossbeam_channel::{unbounded, Receiver, Sender};
use sshr_proto::local_ipc::{self, Endpoint, LocalListener};
use sshr_proto::term::{ErrorCode, ExternalSession, HistoryItem, SessionInfo, SessionKind, SessionState, MAX_RUNNING_SESSIONS};
use sshr_proto::TermMessage;

use super::connection::{self, Connection};
use super::external::{self, Leaders, Registration, Registry};
use super::history::History;
use super::outbox::Outbox;
use super::pty::end_groups;
use super::screen::clamp_size;
use super::session::{default_title, Event, Session};
use super::store::{surplus, Saved, Store};
use super::takeover::InTransfer;
use super::watch::Watch;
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

/// How long to wait for the programs of a closed session, which are killed
/// after a shorter time.
const ENDING_TIMEOUT: Duration = Duration::from_secs(4);

/// `$SSHR_TERM_SOCKET`, else the per-user default.
pub fn endpoint() -> Result<Endpoint> {
    Endpoint::from_env_or(SOCKET_ENV, local_ipc::term_endpoint).context("session service endpoint")
}

/// Where the service records which executable it runs, next to the socket.
pub fn build_stamp_path(endpoint: &Endpoint) -> PathBuf {
    endpoint.path().with_extension("build")
}

/// Identifies an executable by version, path and contents: different builds
/// can have the same version. A mere copy of the same build is the same,
/// because replacing the service ends its sessions.
pub fn build_stamp(exe: &Path) -> io::Result<String> {
    let mut hasher = DefaultHasher::new();
    let mut file = File::open(exe)?;
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.write(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(format!("{}\n{}\n{:016x}\n", env!("CARGO_PKG_VERSION"), exe.display(), hasher.finish()))
}

fn write_build_stamp(endpoint: &Endpoint) -> io::Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    fs::write(build_stamp_path(endpoint), build_stamp(&exe)?)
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
    /// Claude Code processes on this computer.
    registry: Registry,
    leaders: Leaders,
    /// Closed sessions, until their programs have ended.
    ending: Mutex<Vec<Arc<Session>>>,
    in_transfer: InTransfer,
    watch: Watch,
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

/// Claude session a program is started with.
pub struct ClaudeSession {
    pub id: String,
    /// Continue it instead of creating it.
    pub resume: bool,
}

/// A checked request for a new session; a shell without `claude`.
pub struct NewProgram {
    pub claude: Option<ClaudeSession>,
    /// Absolute path.
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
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
            registry: Registry::new(&home),
            leaders: Leaders::default(),
            ending: Mutex::default(),
            in_transfer: InTransfer::default(),
            watch: Watch::default(),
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
        self.watch.remove(id);
    }

    pub fn watch(&self) -> &Watch {
        &self.watch
    }

    pub fn in_transfer(&self) -> &InTransfer {
        &self.in_transfer
    }

    /// Held while deciding about and starting a session.
    pub fn lock_starting(&self) -> MutexGuard<'_, ()> {
        lock(&self.starting)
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
        let active = self.active_sessions(&self.registrations());
        let mut items = lock(&self.history).items().to_vec();
        for item in &mut items {
            item.active_session = active.get(&item.claude_session_id).copied();
        }
        items
    }

    /// Claude Code processes running now, those of this service included.
    pub fn registrations(&self) -> Vec<Registration> {
        self.registry.read(&self.leaders)
    }

    /// Running sessions by the Claude sessions in use there.
    fn active_sessions(&self, registrations: &[Registration]) -> BTreeMap<String, u64> {
        let running = self.infos().into_iter().filter(|info| info.state == SessionState::Running);
        running.flat_map(|info| claude_ids(&info, registrations).into_iter().map(move |id| (id, info.id))).collect()
    }

    /// Sessions running elsewhere. `prompt` finds the first question of one.
    pub fn external_sessions(
        &self,
        registrations: &[Registration],
        prompt: impl FnMut(&str) -> Option<String>,
    ) -> Vec<ExternalSession> {
        let active = self.active_sessions(registrations);
        external::describe(registrations, |id| active.get(id).copied(), prompt)
    }

    /// First question asked in a Claude session.
    pub fn prompt(&self, claude_session_id: &str) -> Option<String> {
        lock(&self.history).prompt(claude_session_id)
    }

    /// File with the conversation of a Claude session.
    pub fn conversation(&self, claude_session_id: &str) -> Option<PathBuf> {
        lock(&self.history).file(claude_session_id)
    }

    /// Directory in which a Claude session can be resumed, if it has a
    /// conversation.
    pub fn conversation_dir(&self, claude_session_id: &str) -> Option<String> {
        lock(&self.history).cwd(claude_session_id)
    }

    /// Whether the Claude session has nothing to resume, which Claude refuses.
    pub fn never_used(&self, claude_session_id: &str) -> bool {
        lock(&self.history).never_used(claude_session_id)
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
        self.wait_until_ended(new.resume.as_deref());
        let _starting = lock(&self.starting);
        let cwd = dirs::resolve(&new.cwd, &self.home)?.to_string_lossy().into_owned();
        self.check_resume(new.kind, new.resume.as_deref())?;
        self.check_capacity()?;
        let claude = (new.kind == SessionKind::Claude).then(|| ClaudeSession {
            resume: new.resume.is_some(),
            id: new.resume.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        });
        self.launch(NewProgram { claude, cwd, cols: new.cols, rows: new.rows }, creator)
    }

    /// Adds a session to the list and starts its program. The caller holds
    /// `lock_starting` and has checked that the session may be started.
    pub fn launch(self: &Arc<Self>, new: NewProgram, creator: &Arc<Outbox>) -> Result<Arc<Session>, Refusal> {
        let kind = if new.claude.is_some() { SessionKind::Claude } else { SessionKind::Shell };
        let resume = new.claude.as_ref().is_some_and(|claude| claude.resume);
        let (cols, rows) = clamp_size(new.cols, new.rows);
        let now = now_secs();
        let session = Session::new(SessionInfo {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            kind,
            title: default_title(kind, &new.cwd),
            cwd: new.cwd,
            claude_session_id: new.claude.map(|claude| claude.id),
            created_at: now,
            last_active_at: now,
            state: SessionState::Running,
            cols,
            rows,
        });
        lock(&self.sessions).insert(session.id, session.clone());
        if let Err(refusal) = self.start(&session, resume, true, creator) {
            lock(&self.sessions).remove(&session.id);
            return Err(refusal);
        }
        self.publish(&session);
        Ok(session)
    }

    /// Tells a client about a session started for it and subscribes it, unless
    /// it has disconnected by now.
    pub fn introduce(&self, session: &Arc<Session>, connection: u64, cols: u16, rows: u16) {
        // A connection is taken off the list before its subscriptions are
        // removed, so none can be left behind.
        let connections = lock(&self.connections);
        let Some(connection) = connections.iter().find(|c| c.id == connection) else { return };
        connection.outbox.push(TermMessage::Created(session.info()));
        if let Err(refusal) = session.attach(connection.id, &connection.outbox, cols, rows) {
            connection.outbox.push(refusal.into_message());
        }
    }

    fn check_resume(&self, kind: SessionKind, claude_id: Option<&str>) -> Result<(), Refusal> {
        let refuse = |message: String| Err(Refusal::new(ErrorCode::InvalidRequest, message));
        let Some(claude_id) = claude_id else { return Ok(()) };
        // The id becomes part of a shell command line.
        if kind != SessionKind::Claude || uuid::Uuid::parse_str(claude_id).is_err() {
            return refuse(format!("不能恢复会话 {claude_id}"));
        }
        if self.in_transfer.contains(claude_id) {
            return refuse("这个会话正在被继续，请稍等".into());
        }
        self.check_unused(claude_id)
    }

    /// Refuses to start a Claude session a second time, here or elsewhere.
    pub fn check_unused(&self, claude_id: &str) -> Result<(), Refusal> {
        let refuse = |message: String| Err(Refusal::new(ErrorCode::InvalidRequest, message));
        let registrations = self.registrations();
        if let Some(id) = self.active_sessions(&registrations).get(claude_id) {
            return refuse(format!("这个 Claude 会话已经在会话 {id} 里运行"));
        }
        if self.is_ending(claude_id, &registrations) {
            return refuse("这个会话原来的 claude 还没有退出，请稍后再试".into());
        }
        let elsewhere = self.external_sessions(&registrations, |_| None);
        match elsewhere.iter().find(|s| s.claude_session_id == claude_id) {
            Some(s) => refuse(format!(
                "这个会话正在别处运行（{}），没有再启动一个。请在会话列表里继续它（需要新版客户端），或先在那里退出 claude",
                s.source_label()
            )),
            None => Ok(()),
        }
    }

    /// Whether a session that was closed or has finished still has a process
    /// using this Claude session.
    fn is_ending(&self, claude_id: &str, registrations: &[Registration]) -> bool {
        let running: BTreeSet<u64> =
            self.infos().iter().filter(|info| info.state == SessionState::Running).map(|info| info.id).collect();
        let left_over = |r: &Registration| r.session_id == claude_id && r.owner.is_some_and(|id| !running.contains(&id));
        let mut ending = lock(&self.ending);
        ending.retain(|session| session.is_ending());
        registrations.iter().any(left_over)
            || ending.iter().any(|session| claude_ids(&session.info(), registrations).iter().any(|id| id == claude_id))
    }

    /// Gives the programs of a session that was just closed time to end
    /// before its Claude session is resumed.
    fn wait_until_ended(&self, claude_id: Option<&str>) {
        let Some(claude_id) = claude_id else { return };
        let deadline = Instant::now() + ENDING_TIMEOUT;
        while Instant::now() < deadline && self.is_ending(claude_id, &self.registrations()) {
            thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn check_not_stopping(&self) -> Result<(), Refusal> {
        if self.stopping.load(Ordering::SeqCst) {
            return Err(Refusal::new(ErrorCode::Io, "会话服务正在停止"));
        }
        Ok(())
    }

    /// Sessions being taken over count as running.
    pub fn check_capacity(&self) -> Result<(), Refusal> {
        let running = self.infos().iter().filter(|info| info.state == SessionState::Running).count();
        if running + self.in_transfer.count() >= MAX_RUNNING_SESSIONS {
            let message = format!("同时运行的会话最多 {MAX_RUNNING_SESSIONS} 个，请先关闭一些");
            return Err(Refusal::new(ErrorCode::TooManySessions, message));
        }
        Ok(())
    }

    /// Runs a finished session again under the same id.
    pub fn restart(self: &Arc<Self>, id: u64, requester: &Arc<Outbox>) -> Result<Arc<Session>, Refusal> {
        let session = self.session(id)?;
        self.wait_until_ended(session.info().claude_session_id.as_deref());
        let _starting = lock(&self.starting);
        let info = session.info();
        if info.state == SessionState::Running {
            return Err(Refusal::new(ErrorCode::InvalidRequest, "会话正在运行，不需要恢复"));
        }
        dirs::resolve(&info.cwd, &self.home)?;
        let resume = info.claude_session_id.as_ref().is_some_and(|id| !self.never_used(id));
        self.check_resume(info.kind, info.claude_session_id.as_deref())?;
        self.check_capacity()?;
        self.start(&session, resume, false, requester)?;
        self.publish(&session);
        Ok(session)
    }

    fn start(self: &Arc<Self>, session: &Arc<Session>, resume: bool, fresh: bool, requester: &Arc<Outbox>) -> Result<(), Refusal> {
        self.check_not_stopping()?;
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
        let leader = session.start(resume, notify).map_err(|e| {
            tracing::error!(id = session.id, error = format!("{e:#}"), "cannot start session");
            Refusal::new(ErrorCode::Io, format!("会话启动失败：{e:#}"))
        })?;
        self.leaders.add(leader, session.id);
        Ok(())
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
            let mut ending = lock(&self.ending);
            ending.retain(|session| session.is_ending());
            ending.push(session);
            drop(ending);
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
            // No session may be started after those to end were collected.
            let _starting = lock(&self.starting);
            let _publishing = lock(&self.publishing);
            self.stopping.store(true, Ordering::SeqCst);
            self.save();
        }
        // The shell may be gone long before the program it ran.
        end_groups(self.all_sessions().iter().flat_map(|s| s.hang_up()).collect());
    }
}

/// Claude sessions in use in a session of this service. What was registered
/// there counts, because the user can switch to another one with `/clear`, or
/// start `claude` in a shell.
fn claude_ids(info: &SessionInfo, registrations: &[Registration]) -> Vec<String> {
    let registered: Vec<String> =
        registrations.iter().filter(|r| r.owner == Some(info.id)).map(|r| r.session_id.clone()).collect();
    if registered.is_empty() {
        info.claude_session_id.clone().into_iter().collect()
    } else {
        registered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_of_the_same_version_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("sshr");
        fs::write(&exe, vec![1u8; 3_000_000]).unwrap();
        let first = build_stamp(&exe).unwrap();
        assert!(first.starts_with(env!("CARGO_PKG_VERSION")));

        // Replaced by an identical file: nothing to update.
        fs::remove_file(&exe).unwrap();
        fs::write(&exe, vec![1u8; 3_000_000]).unwrap();
        assert_eq!(build_stamp(&exe).unwrap(), first);

        let mut rebuilt = vec![1u8; 3_000_000];
        rebuilt[2_500_000] = 2;
        fs::write(&exe, rebuilt).unwrap();
        assert_ne!(build_stamp(&exe).unwrap(), first);
        assert!(build_stamp(&dir.path().join("missing")).is_err());
    }
}
