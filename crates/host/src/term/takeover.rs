//! Continues a Claude session that runs in another terminal: ends the process
//! there, then resumes the session here.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sshr_proto::term::{ErrorCode, ExternalProcess, ExternalSession};
use sshr_proto::TermMessage;

use super::daemon::{ClaudeSession, Daemon, NewProgram};
use super::external::{ask_to_exit, is_running};
use super::outbox::Outbox;
use super::pty::claude_runs;
use super::{dirs, lock, Refusal};

/// How long the process gets to exit. It is never killed.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const EXIT_POLL: Duration = Duration::from_millis(100);

/// What the user agreed to.
pub struct TakeOver {
    pub claude_session_id: String,
    pub process: ExternalProcess,
    pub cols: u16,
    pub rows: u16,
}

/// Claude sessions being taken over. Each one also holds a place among the
/// sessions that may run.
#[derive(Default)]
pub struct InTransfer(Mutex<BTreeSet<String>>);

impl InTransfer {
    pub fn contains(&self, claude_session_id: &str) -> bool {
        lock(&self.0).contains(claude_session_id)
    }

    pub fn count(&self) -> usize {
        lock(&self.0).len()
    }
}

/// Entry in `InTransfer`, removed when dropped.
struct Mark {
    daemon: Arc<Daemon>,
    claude_session_id: String,
}

impl Mark {
    fn set(daemon: &Arc<Daemon>, claude_session_id: &str) -> Mark {
        lock(&daemon.in_transfer().0).insert(claude_session_id.to_string());
        Mark { daemon: daemon.clone(), claude_session_id: claude_session_id.to_string() }
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        lock(&self.daemon.in_transfer().0).remove(&self.claude_session_id);
    }
}

/// The client that asked.
struct Requester {
    connection: u64,
    outbox: Arc<Outbox>,
}

impl Requester {
    fn tell_failure(&self, claude_session_id: &str, message: String) {
        tracing::warn!(connection = self.connection, claude_session_id, message, "session not taken over");
        self.outbox.push(TermMessage::TakeOverFailed { claude_session_id: claude_session_id.into(), message });
    }
}

/// Starts to take a session over. The client learns from `Created` or
/// `TakeOverFailed` how it went.
pub fn start(daemon: &Arc<Daemon>, request: TakeOver, connection: u64, outbox: &Arc<Outbox>) {
    let requester = Requester { connection, outbox: outbox.clone() };
    let id = request.claude_session_id.clone();
    let (mark, cwd) = match prepare(daemon, &request) {
        Ok(prepared) => prepared,
        Err(refusal) => return requester.tell_failure(&id, refusal.message),
    };
    let daemon = daemon.clone();
    // The connection has to go on answering pings meanwhile.
    let result = thread::Builder::new().name("term-takeover".into()).spawn(move || {
        if let Err(message) = transfer(&daemon, &request, mark, cwd, &requester) {
            requester.tell_failure(&request.claude_session_id, message);
        }
    });
    if let Err(e) = result {
        Requester { connection, outbox: outbox.clone() }.tell_failure(&id, format!("没能继续：{e}"));
    }
}

/// Checks everything that can be checked without touching the process, and
/// reserves the session and a place for it. Returns its directory too.
fn prepare(daemon: &Arc<Daemon>, request: &TakeOver) -> Result<(Mark, String), Refusal> {
    let refuse = |message: &str| Err(Refusal::new(ErrorCode::InvalidRequest, message));
    let id = &request.claude_session_id;
    let _starting = daemon.lock_starting();
    daemon.check_not_stopping()?;
    if daemon.in_transfer().contains(id) {
        return refuse("这个会话正在被继续，请稍等");
    }
    let session = confirm(daemon, request)?;
    let cwd = daemon.conversation_dir(id).unwrap_or(session.cwd);
    let cwd = dirs::resolve(&cwd, daemon.home())?.to_string_lossy().into_owned();
    daemon.check_capacity()?;
    Ok((Mark::set(daemon, id), cwd))
}

/// The session the user agreed to take over, if it still is as it was then
/// and may be taken over.
fn confirm(daemon: &Daemon, request: &TakeOver) -> Result<ExternalSession, Refusal> {
    let refuse = |message: &str| Err(Refusal::new(ErrorCode::InvalidRequest, message));
    let wanted = |s: &ExternalSession| s.process == request.process && s.claude_session_id == request.claude_session_id;
    let Some(session) = daemon.external_sessions(&daemon.registrations(), |_| None).into_iter().find(wanted) else {
        return refuse("原来的 claude 已经结束，或换了会话，没有继续。请看最新的列表");
    };
    match &session.take_over_blocked {
        Some(reason) => refuse(reason),
        None => Ok(session),
    }
}

/// Ends the process and starts the session here. Fails with a message for
/// the user.
fn transfer(daemon: &Arc<Daemon>, request: &TakeOver, mark: Mark, cwd: String, requester: &Requester) -> Result<(), String> {
    let (id, process) = (&request.claude_session_id, request.process);
    check_claude(Path::new(&cwd))?;
    // The user may have gone on working there during the lookup.
    daemon.check_not_stopping().and_then(|()| confirm(daemon, request)).map_err(|refusal| refusal.message)?;
    tracing::info!(pid = process.pid, started_at = process.started_at, claude_session_id = id, "asking claude to exit");
    ask_to_exit(process).map_err(|e| format!("不能结束原来的 claude：{e}"))?;
    if !wait_for_exit(process) {
        return Err("原来的 claude 还没有退出，没有继续；它稍后可能自己退出，退出后可以从历史会话里恢复".into());
    }
    tracing::info!(pid = process.pid, claude_session_id = id, "claude has exited");
    let session = {
        let _starting = daemon.lock_starting();
        let resumed = daemon.check_unused(id).and_then(|()| {
            let claude = ClaudeSession { id: id.clone(), resume: !daemon.never_used(id) };
            daemon.launch(NewProgram { claude: Some(claude), cwd, cols: request.cols, rows: request.rows }, &requester.outbox)
        });
        // Only now, because the session is in the list.
        drop(mark);
        resumed.map_err(|refusal| {
            format!("原来的 claude 已经结束，但没能在这里继续（{}）。可以稍后从历史会话里恢复", refusal.message)
        })?
    };
    daemon.introduce(&session, requester.connection, request.cols, request.rows);
    Ok(())
}

/// Without `claude` the session could not go on here, so the process elsewhere
/// must not be ended.
fn check_claude(cwd: &Path) -> Result<(), String> {
    match claude_runs(cwd) {
        Ok(true) => Ok(()),
        Ok(false) => Err("被控端运行不了 claude 命令，没有继续，原来的 claude 仍在运行。请先确认新开的终端里能运行 claude".into()),
        Err(e) => Err(format!("不能确认被控端能不能运行 claude（{e:#}），没有继续，原来的 claude 仍在运行")),
    }
}

fn wait_for_exit(process: ExternalProcess) -> bool {
    let deadline = Instant::now() + EXIT_TIMEOUT;
    while is_running(process) {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(EXIT_POLL);
    }
    true
}
