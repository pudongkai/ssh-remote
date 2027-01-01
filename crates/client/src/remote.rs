//! The child process (ssh or `--command`) whose stdio carries the protocol.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

/// Number of stderr lines kept for error reports.
const STDERR_TAIL_LINES: usize = 10;
/// Longer lines are cut to this many characters in the tail.
const STDERR_TAIL_LINE_CHARS: usize = 300;

/// The process to start: `program` with `args`, then on Windows `raw_arg`
/// appended to the command line as is (for `cmd`, whose quoting rules differ
/// from the ones `Command` applies to ordinary arguments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportCommand {
    pub program: String,
    pub args: Vec<String>,
    pub raw_arg: Option<String>,
}

impl TransportCommand {
    pub fn new(program: impl Into<String>, args: Vec<String>) -> TransportCommand {
        TransportCommand { program: program.into(), args, raw_arg: None }
    }

    fn build(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        #[cfg(windows)]
        if let Some(raw) = &self.raw_arg {
            use std::os::windows::process::CommandExt;
            cmd.raw_arg(raw);
        }
        #[cfg(not(windows))]
        debug_assert!(self.raw_arg.is_none(), "raw arguments are only used on Windows");
        cmd
    }
}

/// Shared handle so the UI thread can kill a session that is stuck in a blocking read.
#[derive(Clone)]
pub struct RemoteProcess {
    child: Arc<Mutex<Child>>,
    stderr_tail: StderrTail,
}

/// The last lines the process wrote to stderr (ssh errors, host messages).
#[derive(Clone, Default)]
pub struct StderrTail(Arc<Mutex<VecDeque<String>>>);

impl StderrTail {
    fn push(&self, line: &[u8]) {
        let line: String = String::from_utf8_lossy(line).trim_end().chars().take(STDERR_TAIL_LINE_CHARS).collect();
        let mut lines = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if lines.len() == STDERR_TAIL_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    pub fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }
}

/// Protocol pipes of a freshly spawned process.
pub struct RemoteIo {
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub stderr_pump: JoinHandle<()>,
}

impl RemoteProcess {
    /// Starts `command` with extra environment variables `env`. Its stderr is
    /// copied to ours.
    pub fn spawn(command: &TransportCommand, env: &[(String, OsString)]) -> Result<(RemoteProcess, RemoteIo)> {
        RemoteProcess::start(command, env, true)
    }

    /// `spawn` without copying stderr, for when our terminal shows something else.
    pub fn spawn_quiet(command: &TransportCommand, env: &[(String, OsString)]) -> Result<(RemoteProcess, RemoteIo)> {
        RemoteProcess::start(command, env, false)
    }

    fn start(command: &TransportCommand, env: &[(String, OsString)], echo: bool) -> Result<(RemoteProcess, RemoteIo)> {
        let program = &command.program;
        tracing::info!(program, args = ?command.args, raw = ?command.raw_arg, "starting transport process");
        let mut cmd = command.build();
        let mut child = sshr_proto::process::configure_background(&mut cmd)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to start {program}"))?;
        let stdin = child.stdin.take().context("child stdin")?;
        let stdout = child.stdout.take().context("child stdout")?;
        let stderr = child.stderr.take().context("child stderr")?;
        let stderr_tail = StderrTail::default();
        let stderr_pump = pump_stderr(stderr, stderr_tail.clone(), echo);
        let process = RemoteProcess { child: Arc::new(Mutex::new(child)), stderr_tail };
        Ok((process, RemoteIo { stdin, stdout, stderr_pump }))
    }

    pub fn stderr_tail(&self) -> StderrTail {
        self.stderr_tail.clone()
    }

    fn lock(&self) -> MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Exit code once the process has been reaped (`finish`), else `None`.
    pub fn exit_code(&self) -> Option<i32> {
        self.lock().try_wait().ok().flatten().and_then(|status| status.code())
    }

    pub fn kill(&self) {
        let mut child = self.lock();
        if matches!(child.try_wait(), Ok(None)) {
            tracing::info!(pid = child.id(), "killing transport process");
            let _ = child.kill();
        }
    }

    /// Waits up to `timeout` for a voluntary exit, then kills and reaps the process.
    pub fn finish(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            match self.lock().try_wait() {
                Ok(Some(status)) => {
                    tracing::info!(%status, "transport process exited");
                    return;
                }
                Ok(None) if Instant::now() < deadline => {}
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!(error = %e, "cannot query transport process");
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.kill();
        let _ = self.lock().wait();
    }
}

/// Logs the ssh client's version (`ssh -V`) once per process: which
/// askpass variables it honours depends on it.
pub fn log_ssh_version(program: &str) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut cmd = Command::new(program);
        match sshr_proto::process::configure_background(&mut cmd).arg("-V").stdin(Stdio::null()).output() {
            Ok(out) => {
                let version = String::from_utf8_lossy(&out.stderr);
                tracing::info!(program, version = version.trim(), "ssh client version");
            }
            Err(e) => tracing::warn!(program, error = %e, "cannot run ssh -V"),
        }
    });
}

/// Keeps the last lines of the child's stderr (ssh errors, host logs) in
/// `tail`; with `echo` it is also copied to our stderr, line by line.
fn pump_stderr(stderr: ChildStderr, tail: StderrTail, echo: bool) -> JoinHandle<()> {
    thread::Builder::new()
        .name("sshr-remote-stderr".into())
        .spawn(move || {
            let mut out = io::stderr();
            for line in BufReader::new(stderr).split(b'\n') {
                let Ok(line) = line else { break };
                tail.push(&line);
                if !echo {
                    continue;
                }
                // One write per line so it does not interleave with our own log lines.
                let mut buf = Vec::with_capacity(line.len() + 10);
                buf.extend_from_slice(b"[remote] ");
                buf.extend_from_slice(&line);
                buf.push(b'\n');
                let _ = out.write_all(&buf);
            }
        })
        .expect("spawn stderr thread")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_last_lines() {
        let tail = StderrTail::default();
        for i in 0..15 {
            tail.push(format!("line {i}\r").as_bytes());
        }
        let lines = tail.lines();
        assert_eq!(lines.len(), STDERR_TAIL_LINES);
        assert_eq!(lines.first().map(String::as_str), Some("line 5"));
        assert_eq!(lines.last().map(String::as_str), Some("line 14"));
    }

    #[cfg(unix)]
    #[test]
    fn collects_stderr_of_the_process() {
        let args = vec!["-c".to_string(), "echo one >&2; echo two >&2; exit 3".to_string()];
        let (process, io) = RemoteProcess::spawn(&TransportCommand::new("sh", args), &[]).unwrap();
        process.finish(Duration::from_secs(5));
        io.stderr_pump.join().unwrap();
        assert_eq!(process.stderr_tail().lines(), ["one", "two"]);
        assert_eq!(process.exit_code(), Some(3));
    }
}
