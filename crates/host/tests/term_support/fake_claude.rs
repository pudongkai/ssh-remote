//! Stand-ins for `claude` started outside the session service.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde_json::{json, Value};
use sshr_proto::term::ExternalProcess;
use sshr_proto::test_support::poll_until;

use super::WAIT;

/// What the stand-in does when it is asked to exit.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OnTerm {
    Exit,
    ExitLater,
    /// Exits after `let_exit`.
    ExitWhenTold,
    Ignore,
}

/// A process in a terminal of its own that looks like Claude Code.
pub struct FakeClaude {
    child: Box<dyn Child + Send + Sync>,
    _terminal: Box<dyn MasterPty + Send>,
    file: PathBuf,
    record: Value,
    pub process: ExternalProcess,
}

impl FakeClaude {
    /// Starts and registers it under `home`, working in `cwd`.
    pub fn start(home: &Path, session_id: &str, cwd: &Path, on_term: OnTerm) -> FakeClaude {
        let action = match on_term {
            OnTerm::Exit => "rm -f \"$1/$$.json\"; exit 0",
            OnTerm::ExitLater => "touch \"$1/$$.asked\"; sleep 1; rm -f \"$1/$$.json\"; exit 0",
            OnTerm::ExitWhenTold => {
                "touch \"$1/$$.asked\"; until [ -e \"$1/$$.go\" ]; do sleep 0.1; done; rm -f \"$1/$$.json\"; exit 0"
            }
            OnTerm::Ignore => "",
        };
        let script = format!("trap '{action}' TERM; touch \"$1/$$.ready\"; while :; do sleep 0.1; done");
        let dir = home.join(".claude/sessions");
        fs::create_dir_all(&dir).unwrap();
        let size = PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 };
        let pair = native_pty_system().openpty(size).unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", &script, "claude"]);
        command.arg(&dir);
        command.cwd(cwd);
        let child = pair.slave.spawn_command(command).unwrap();
        let pid = child.process_id().unwrap();
        let ready = dir.join(format!("{pid}.ready"));
        poll_until(WAIT, || ready.exists()).expect("stand-in is up");
        let (started, started_at) = start_time(pid);
        let record = json!({"pid": pid, "sessionId": session_id, "cwd": cwd, "procStart": started, "entrypoint": "cli",
            "status": "idle", "kind": "interactive"});
        let file = dir.join(format!("{pid}.json"));
        let process = ExternalProcess { pid, started_at };
        let fake = FakeClaude { child, _terminal: pair.master, file, record, process };
        fake.write();
        fake
    }

    fn write(&self) {
        let new = self.file.with_extension("new");
        fs::write(&new, self.record.to_string()).unwrap();
        fs::rename(new, &self.file).unwrap();
    }

    /// Changes one field of the registration.
    pub fn register(&mut self, key: &str, value: &str) {
        self.record[key] = value.into();
        self.write();
    }

    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Ends it as if it was killed, so its registration stays.
    pub fn kill(&mut self) {
        self.signal(libc::SIGKILL);
        self.child.wait().unwrap();
    }

    pub fn signal(&self, signal: libc::c_int) {
        // SAFETY: signals the child this test started and has not collected.
        unsafe { libc::kill(self.process.pid as libc::pid_t, signal) };
    }

    /// Waits until a stand-in that exits later was asked to.
    pub fn wait_asked(&self) {
        let asked = self.file.with_extension("asked");
        poll_until(WAIT, || asked.exists()).expect("asked to exit");
    }

    pub fn let_exit(&self) {
        fs::write(self.file.with_extension("go"), "").unwrap();
    }

    pub fn is_stopped(&self) -> bool {
        let ps = Command::new("/bin/ps").args(["-o", "state=", "-p", &self.process.pid.to_string()]).output().unwrap();
        ps.stdout.starts_with(b"T")
    }
}

impl Drop for FakeClaude {
    fn drop(&mut self) {
        if self.is_running() {
            self.kill();
        }
    }
}

/// Start of a process as text in UTC and in Unix seconds.
fn start_time(pid: u32) -> (String, u64) {
    let text = |command: &mut Command| String::from_utf8(command.output().unwrap().stdout).unwrap().trim().to_string();
    let lookup = ["-o", "lstart=", "-p", &pid.to_string()];
    let started = text(Command::new("/bin/ps").args(lookup).env("LC_ALL", "C").env("TZ", "UTC"));
    let parse = ["-j", "-u", "-f", "%a %b %e %H:%M:%S %Y", &started, "+%s"];
    let seconds = text(Command::new("/bin/date").args(parse).env("LC_ALL", "C"));
    (started, seconds.parse().unwrap())
}
