//! Installs and removes the `com.sshr.host` LaunchAgent, which runs
//! `<this executable> serve` in the user's GUI session.
//!
//! The plist lives outside `~/Library/LaunchAgents`, so launchd loads it only
//! when `install` bootstraps it: the service runs until logout or restart and
//! does not start at login. Opening the app again starts it.

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use sshr_proto::paths;

use crate::server;

pub const LABEL: &str = "com.sshr.host";

/// bootout returns before the job is gone; bootstrap fails until it is.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// A service that crashes right after start would pass one check, so it must
/// still be up with the same pid after this long.
const STABLE_AFTER: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(200);

/// Files the agent uses.
#[derive(Debug, Clone)]
pub struct Layout {
    pub exe: PathBuf,
    pub plist: PathBuf,
    /// Plist location of older installs, which made the service start at login.
    pub login_plist: PathBuf,
    pub log_dir: PathBuf,
    pub socket: PathBuf,
    pub build_stamp: PathBuf,
}

impl Layout {
    pub fn current() -> Result<Layout> {
        let dirs = paths::Dirs::current().context("user directories")?;
        let home = paths::home_dir().context("home directory")?;
        let exe = std::env::current_exe().context("current executable")?;
        let exe = exe.canonicalize().with_context(|| format!("resolve {}", exe.display()))?;
        let endpoint = server::endpoint()?;
        Ok(Layout {
            exe,
            plist: dirs.data.join(format!("{LABEL}.plist")),
            login_plist: home.join(format!("Library/LaunchAgents/{LABEL}.plist")),
            log_dir: dirs.log,
            socket: endpoint.path().to_path_buf(),
            build_stamp: server::build_stamp_path(&endpoint)?,
        })
    }
}

/// Writes the LaunchAgent for the current executable and (re)starts it. The
/// agent runs `<exe> <service_prefix...> serve`. Returns the service pid.
pub fn install(service_prefix: &[&str]) -> Result<u32> {
    let layout = Layout::current()?;
    tracing::info!(exe = %layout.exe.display(), plist = %layout.plist.display(), "installing service");
    check_install_location(&layout.exe)?;
    let agent = Agent::gui()?;
    agent.stop()?;
    remove_stale_socket(&layout.socket)?;
    remove_file_if_present(&layout.login_plist)?;
    let args: Vec<&str> = service_prefix.iter().copied().chain(["serve"]).collect();
    write_plist(&layout, &args)?;
    agent.bootstrap(&layout.plist)?;
    let pid = agent.wait_running(&layout)?;
    tracing::info!(pid, socket = %layout.socket.display(), "service is running");
    Ok(pid)
}

/// Whether the service is loaded and running.
pub fn service_running() -> bool {
    Agent::gui().ok().and_then(|agent| agent.status()).is_some_and(|status| status.running)
}

/// Whether the running service was started from a different copy of the
/// executable than this one, e.g. the app was replaced by a new version while
/// the old service kept running. Services that predate the build stamp count
/// as outdated.
pub fn service_outdated() -> bool {
    let Ok(layout) = Layout::current() else { return false };
    let Ok(ours) = server::exe_fingerprint(&layout.exe) else { return false };
    let running = fs::read_to_string(&layout.build_stamp).unwrap_or_default();
    running.trim() != ours
}

/// Stops the service and removes the plist and socket. The app and logs stay.
pub fn uninstall() -> Result<()> {
    let layout = Layout::current()?;
    tracing::info!(plist = %layout.plist.display(), "uninstalling service");
    Agent::gui()?.stop()?;
    remove_file_if_present(&layout.plist)?;
    remove_file_if_present(&layout.login_plist)?;
    remove_stale_socket(&layout.socket)?;
    remove_file_if_present(&layout.build_stamp)?;
    tracing::info!(logs = %layout.log_dir.display(), "service uninstalled, logs kept");
    Ok(())
}

/// Refuses to point the agent at a copy that will disappear: the read-only
/// disk image, or the temporary copy macOS runs quarantined apps from.
fn check_install_location(exe: &Path) -> Result<()> {
    let translocated = exe.to_string_lossy().contains("/AppTranslocation/");
    if translocated || is_read_only(exe) {
        bail!(
            "SSHRemote.app 正在从只读位置运行（{}）。请先把它拖到“应用程序”文件夹，再从那里打开。",
            exe.display()
        );
    }
    Ok(())
}

fn is_read_only(path: &Path) -> bool {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: statvfs only writes into `stat`; `c_path` is a valid C string.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        libc::statvfs(c_path.as_ptr(), &mut stat) == 0 && (stat.f_flag & libc::ST_RDONLY) != 0
    }
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => {
            tracing::info!(file = %path.display(), "removed");
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("remove {}", path.display())),
    }
}

/// Only a socket: never delete a regular file someone put at that path.
fn remove_stale_socket(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            tracing::info!(socket = %path.display(), "removing stale socket");
            fs::remove_file(path).with_context(|| format!("remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn write_plist(layout: &Layout, args: &[&str]) -> Result<()> {
    // Same directory as the socket, which the server requires to be 0700.
    if let Some(dir) = layout.plist.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("create {}", dir.display()))?;
    }
    fs::create_dir_all(&layout.log_dir).with_context(|| format!("create {}", layout.log_dir.display()))?;
    fs::write(&layout.plist, render_plist(&layout.exe, args, &layout.log_dir))
        .with_context(|| format!("write {}", layout.plist.display()))?;
    let lint = run("plutil", &["-lint".as_ref(), "-s".as_ref(), layout.plist.as_os_str()])?;
    if !lint.status.success() {
        bail!("plutil rejected {}: {}", layout.plist.display(), output_text(&lint));
    }
    tracing::info!(plist = %layout.plist.display(), "wrote plist");
    Ok(())
}

/// `args` follow `exe` in ProgramArguments.
pub fn render_plist(exe: &Path, args: &[&str], log_dir: &Path) -> String {
    let program: String = std::iter::once(exe.to_string_lossy().into_owned())
        .chain(args.iter().map(|a| a.to_string()))
        .map(|a| format!("\t\t<string>{}</string>\n", xml_escape(&a)))
        .collect();
    let log = xml_escape(&log_dir.join("sshr-host.launchd.log").to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
{program}	</array>
	<!-- Screen capture and input injection only work inside the logged-in GUI session. -->
	<key>LimitLoadToSessionType</key>
	<string>Aqua</string>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
	<key>ThrottleInterval</key>
	<integer>10</integer>
	<!-- The service writes its own log to ~/Library/Logs/sshr-host.log; this file catches panics and early errors. -->
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#
    )
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// State parsed from `launchctl print`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Status {
    running: bool,
    pid: Option<u32>,
}

/// Reads the job's top-level `state = ...` and `pid = ...` lines.
fn parse_status(print: &str) -> Status {
    let mut status = Status::default();
    let mut seen_state = false;
    for line in print.lines() {
        let Some((key, value)) = line.trim().split_once(" = ") else { continue };
        match key {
            "state" if !seen_state => {
                seen_state = true;
                status.running = value == "running";
            }
            "pid" if status.pid.is_none() => status.pid = value.parse().ok(),
            _ => {}
        }
    }
    status
}

/// The LaunchAgent in the current user's GUI domain.
struct Agent {
    domain: String,
    target: String,
}

impl Agent {
    fn gui() -> Result<Agent> {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let domain = format!("gui/{uid}");
        Ok(Agent { target: format!("{domain}/{LABEL}"), domain })
    }

    /// `None` if the job is not loaded.
    fn status(&self) -> Option<Status> {
        let out = run("launchctl", &["print".as_ref(), self.target.as_ref()]).ok()?;
        out.status.success().then(|| parse_status(&String::from_utf8_lossy(&out.stdout)))
    }

    fn stop(&self) -> Result<()> {
        if self.status().is_none() {
            tracing::info!(target = %self.target, "service not loaded");
            return Ok(());
        }
        let out = run("launchctl", &["bootout".as_ref(), self.target.as_ref()])?;
        tracing::info!(target = %self.target, status = %out.status, output = %output_text(&out), "launchctl bootout");
        let deadline = Instant::now() + STOP_TIMEOUT;
        while Instant::now() < deadline {
            if self.status().is_none() {
                tracing::info!("service unloaded");
                return Ok(());
            }
            thread::sleep(POLL);
        }
        bail!("{LABEL} is still loaded {}s after bootout", STOP_TIMEOUT.as_secs())
    }

    fn bootstrap(&self, plist: &Path) -> Result<()> {
        let out = run("launchctl", &["bootstrap".as_ref(), self.domain.as_ref(), plist.as_os_str()])?;
        tracing::info!(domain = %self.domain, status = %out.status, output = %output_text(&out), "launchctl bootstrap");
        if !out.status.success() {
            bail!("launchctl bootstrap {} failed: {}", self.domain, output_text(&out));
        }
        Ok(())
    }

    /// The stale socket is removed before bootstrap, so the socket existing
    /// means this instance created it.
    fn up(&self, socket: &Path) -> Option<u32> {
        let status = self.status()?;
        let socket_ok = fs::symlink_metadata(socket).is_ok_and(|m| m.file_type().is_socket());
        (status.running && socket_ok).then_some(status.pid).flatten()
    }

    fn wait_running(&self, layout: &Layout) -> Result<u32> {
        let deadline = Instant::now() + START_TIMEOUT;
        while Instant::now() < deadline {
            if let Some(pid) = self.up(&layout.socket) {
                thread::sleep(STABLE_AFTER);
                if self.up(&layout.socket) == Some(pid) {
                    return Ok(pid);
                }
                bail!("{LABEL} stopped or restarted right after starting; {}", log_hint(layout));
            }
            thread::sleep(POLL);
        }
        bail!("{LABEL} did not start within {}s; {}", START_TIMEOUT.as_secs(), log_hint(layout))
    }
}

fn log_hint(layout: &Layout) -> String {
    let dir = layout.log_dir.display();
    format!("see {dir}/sshr-host.log and {dir}/sshr-host.launchd.log")
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<Output> {
    Command::new(program).args(args).output().with_context(|| format!("run {program}"))
}

fn output_text(out: &Output) -> String {
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        if !text.is_empty() {
            text.push_str("; ");
        }
        text.push_str(err.trim());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_xml_special_characters() {
        assert_eq!(xml_escape(r#"a&b<c>"d'"#), "a&amp;b&lt;c&gt;&quot;d&apos;");
        assert_eq!(xml_escape("/Applications/中文 app"), "/Applications/中文 app");
    }

    /// plutil validation lives in tests/install_plist.rs: spawning processes
    /// here would race with the socket tests that check for leaked listeners.
    #[test]
    fn rendered_plist_escapes_paths() {
        let plist = render_plist(Path::new("/Apps/A & <B>.app/sshr"), &["host", "serve"], Path::new("/Users/x/Library/Logs"));
        let program = "<string>/Apps/A &amp; &lt;B&gt;.app/sshr</string>\n\t\t<string>host</string>\n\t\t<string>serve</string>\n\t</array>";
        assert!(plist.contains(program), "{plist}");
        assert!(plist.contains("<string>/Users/x/Library/Logs/sshr-host.launchd.log</string>"), "{plist}");
    }

    #[test]
    fn parses_launchctl_print() {
        let print = "gui/501/com.sshr.host = {\n\tactive count = 1\n\tstate = running\n\tpid = 4242\n\tendpoints = {\n\t\tstate = waiting\n\t}\n}\n";
        assert_eq!(parse_status(print), Status { running: true, pid: Some(4242) });
        let stopped = "gui/501/com.sshr.host = {\n\tstate = not running\n}\n";
        assert_eq!(parse_status(stopped), Status { running: false, pid: None });
    }

    #[test]
    fn rejects_read_only_and_translocated_locations() {
        let translocated = Path::new("/private/var/folders/x/AppTranslocation/ABC/d/SSHRemoteHost.app/Contents/MacOS/sshr-host");
        assert!(check_install_location(translocated).is_err());
        let exe = std::env::current_exe().unwrap();
        assert!(check_install_location(&exe).is_ok());
    }

    #[test]
    fn stale_socket_removal_only_touches_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("host.sock");
        fs::write(&file, b"not a socket").unwrap();
        remove_stale_socket(&file).unwrap();
        assert!(file.exists());
        fs::remove_file(&file).unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(&file).unwrap();
        remove_stale_socket(&file).unwrap();
        assert!(!file.exists());
    }
}
