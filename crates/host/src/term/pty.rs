//! Pseudo-terminal and child process of one session.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{BorrowedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use sshr_proto::crossbeam_channel::{self, Receiver, Sender};
use sshr_proto::term::SessionKind;

/// How long a session's processes get to finish after SIGHUP.
const HANGUP_GRACE: Duration = Duration::from_secs(3);

/// How long the user's shell may take to start and run `claude --version`.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Input accepted but not yet read by the program.
const MAX_QUEUED_INPUT: usize = 1024 * 1024;

/// Variables of the terminal or Claude session that started the service.
/// They describe that one, not the terminal provided here.
const FOREIGN_ENV: [&str; 6] =
    ["TERM_PROGRAM", "TERM_PROGRAM_VERSION", "TERM_SESSION_ID", "CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SSE_PORT"];

/// How to start Claude Code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeStart<'a> {
    New(&'a str),
    Resume(&'a str),
}

/// Arguments for the user's shell.
fn shell_args(claude: Option<ClaudeStart>) -> Vec<String> {
    match claude {
        None => vec!["-l".into()],
        Some(ClaudeStart::New(id)) => run_args(format!("claude --session-id {id}")),
        Some(ClaudeStart::Resume(id)) => run_args(format!("claude --resume {id}")),
    }
}

/// Runs a command line in an interactive login shell, so PATH, aliases and
/// proxy settings match the user's terminal.
fn run_args(line: String) -> Vec<String> {
    ["-l", "-i", "-c"].into_iter().map(String::from).chain([line]).collect()
}

/// Whether `claude` runs in a session started in `cwd`. Asks a shell set up
/// the same way, terminal included, because only that knows the user's PATH.
/// It is run, as `command -v` is content with an alias for a missing program.
pub fn claude_runs(cwd: &Path) -> Result<bool> {
    let pair = native_pty_system().openpty(size(80, 24)).context("open pseudo-terminal")?;
    let mut output = pair.master.try_clone_reader().context("clone terminal reader")?;
    let mut child = pair.slave.spawn_command(command(cwd, run_args("claude --version".into()))).context("start the shell")?;
    drop(pair.slave);
    // A full terminal would block the shell.
    thread::spawn(move || io::copy(&mut output, &mut io::sink()));
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().context("wait for the shell")? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the shell did not answer in time");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn command(cwd: &Path, args: Vec<String>) -> CommandBuilder {
    let shell = std::env::var_os("SHELL").filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    let mut cmd = CommandBuilder::new(shell);
    cmd.args(args);
    cmd.cwd(cwd);
    cmd.env("PWD", cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    if std::env::var_os("LANG").is_none() {
        cmd.env("LANG", "en_US.UTF-8");
    }
    FOREIGN_ENV.iter().for_each(|name| cmd.env_remove(name));
    cmd
}

/// A running session's terminal. Dropping it closes the service's side.
pub struct Pty {
    master: Box<dyn MasterPty + Send>,
    leader: libc::pid_t,
    input: Sender<Vec<u8>>,
    queued: Arc<AtomicUsize>,
}

/// What the session's reader thread needs.
pub struct PtyOutput {
    pub reader: Box<dyn Read + Send>,
    pub child: Box<dyn Child + Send + Sync>,
}

impl Pty {
    pub fn spawn(kind: SessionKind, cwd: &Path, claude: Option<ClaudeStart>, cols: u16, rows: u16) -> Result<(Pty, PtyOutput)> {
        let pair = native_pty_system().openpty(size(cols, rows)).context("open pseudo-terminal")?;
        let child = pair.slave.spawn_command(command(cwd, shell_args(claude))).context("start the shell")?;
        let leader = child.process_id().and_then(|pid| pid.try_into().ok()).context("child has no pid")?;
        let reader = pair.master.try_clone_reader().context("clone terminal reader")?;
        let writer = clone_master(pair.master.as_raw_fd().context("terminal has no descriptor")?)?;
        let (input, queue) = crossbeam_channel::unbounded();
        let queued = Arc::new(AtomicUsize::new(0));
        let counter = queued.clone();
        thread::Builder::new().name("term-input".into()).spawn(move || write_input(writer, &queue, &counter))?;
        tracing::info!(?kind, cwd = %cwd.display(), leader, cols, rows, "terminal started");
        Ok((Pty { master: pair.master, leader, input, queued }, PtyOutput { reader, child }))
    }

    /// Queues `data` for the program; a thread writes it, because a program
    /// that does not read its input blocks the writer.
    pub fn write(&self, data: Vec<u8>) -> io::Result<()> {
        if self.queued.fetch_add(data.len(), Ordering::Relaxed) + data.len() > MAX_QUEUED_INPUT {
            self.queued.fetch_sub(data.len(), Ordering::Relaxed);
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "the program is not reading its input"));
        }
        self.input.send(data).map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Err(e) = self.master.resize(size(cols, rows)) {
            tracing::warn!(error = %e, leader = self.leader, "resize failed");
        }
    }

    /// Process groups to end with the session: the shell and whatever runs
    /// in the foreground.
    fn groups(&self) -> Vec<libc::pid_t> {
        let mut groups = vec![self.leader];
        groups.extend(self.master.process_group_leader().filter(|&pgid| pgid != self.leader));
        groups
    }

    /// Tells the session's programs that their terminal is going away.
    pub fn hang_up(&self) -> Vec<libc::pid_t> {
        let groups = self.groups();
        signal(&groups, libc::SIGHUP);
        // A stopped program handles SIGHUP only once it runs again.
        signal(&groups, libc::SIGCONT);
        groups
    }

    /// Ends the session's programs in the background, by force if they
    /// ignore the hangup. Returns their process groups.
    pub fn terminate(self) -> Vec<libc::pid_t> {
        let groups = self.hang_up();
        let ending = groups.clone();
        thread::spawn(move || {
            end_groups(groups);
            drop(self);
        });
        ending
    }

    /// The shell, which leads the terminal session of everything it runs.
    pub fn leader(&self) -> libc::pid_t {
        self.leader
    }
}

/// Waits for process groups that were told to hang up, and kills those that
/// are still there after `HANGUP_GRACE`.
pub fn end_groups(mut groups: Vec<libc::pid_t>) {
    let deadline = Instant::now() + HANGUP_GRACE;
    loop {
        groups.retain(|&pgid| group_exists(pgid));
        if groups.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    tracing::info!(?groups, "still running after hangup, killing");
    signal(&groups, libc::SIGKILL);
}

pub fn group_exists(pgid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only checks for existence.
    unsafe { libc::killpg(pgid, 0) == 0 }
}

fn signal(groups: &[libc::pid_t], signal: libc::c_int) {
    for &pgid in groups {
        // SAFETY: plain syscall; a group that is already gone yields ESRCH.
        unsafe { libc::killpg(pgid, signal) };
    }
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }
}

/// A plain handle for writing. The library's own writer sends a newline and
/// EOF when dropped, which would run a half-typed command line.
fn clone_master(fd: RawFd) -> io::Result<File> {
    // SAFETY: the descriptor belongs to the master, which outlives this call.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    borrowed.try_clone_to_owned().map(File::from)
}

fn write_input(mut writer: File, queue: &Receiver<Vec<u8>>, queued: &AtomicUsize) {
    for data in queue {
        let result = writer.write_all(&data);
        queued.fetch_sub(data.len(), Ordering::Relaxed);
        if let Err(e) = result {
            tracing::debug!(error = %e, "terminal input ended");
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_arguments() {
        assert_eq!(shell_args(None), ["-l"]);
        assert_eq!(shell_args(Some(ClaudeStart::New("a-1"))), ["-l", "-i", "-c", "claude --session-id a-1"]);
        assert_eq!(shell_args(Some(ClaudeStart::Resume("a-1"))), ["-l", "-i", "-c", "claude --resume a-1"]);
    }
}
