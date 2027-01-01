//! Installs and removes the `com.sshr.host` LaunchAgent, which runs
//! `<this executable> serve` in the user's GUI session, together with the
//! terminal session service (`sessiond`).
//!
//! The host's plist lives outside `~/Library/LaunchAgents`, so launchd loads it only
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

use super::{output_text, remove_file_if_present, sessiond, xml_escape, RunningSessions};
use crate::server;

pub const LABEL: &str = "com.sshr.host";

/// Directory of the executable inside the app.
const APP_EXE_DIR: &str = "SSHRemote.app/Contents/MacOS";

/// bootout returns before the job is gone; bootstrap fails until it is.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// A service that crashes right after start would pass one check, so it must
/// still be up with the same pid after this long.
const STABLE_AFTER: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(200);

/// Exit status of `launchctl print` for a job that is not loaded.
const SERVICE_NOT_FOUND: i32 = 113;
/// The same while the user is not logged in to the desktop, when there is no
/// GUI domain and so no job in it.
const DOMAIN_NOT_FOUND: i32 = 112;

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
/// agent runs `<exe> <service_prefix...> serve`. Also sets up the session
/// service, which keeps running if it is current. Returns the host's pid.
pub fn install(service_prefix: &[&str]) -> Result<u32> {
    let layout = Layout::current()?;
    tracing::info!(exe = %layout.exe.display(), plist = %layout.plist.display(), "installing service");
    check_install_location(&layout.exe)?;
    let agent = Agent::gui(LABEL);
    agent.stop()?;
    remove_stale_socket(&layout.socket)?;
    remove_file_if_present(&layout.login_plist)?;
    let args: Vec<&str> = service_prefix.iter().copied().chain(["serve"]).collect();
    // Same directory as the socket, which the server requires to be 0700.
    let dir = layout.plist.parent().context("plist has no directory")?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).with_context(|| format!("create {}", dir.display()))?;
    write_plist(&layout.plist, &render_plist(LABEL, &layout.exe, &args, &layout.log_dir), &layout.log_dir)?;
    agent.bootstrap(&layout.plist)?;
    let pid = agent.wait_running(&layout.socket, &log_hint(&layout.log_dir, "sshr-host"))?;
    tracing::info!(pid, socket = %layout.socket.display(), "service is running");
    sessiond::install(&layout.exe, service_prefix).context("install the session service")?;
    Ok(pid)
}

/// Whether the service is loaded and running.
pub fn service_running() -> bool {
    running_pid().is_some()
}

/// Pid of the running host service.
pub fn running_pid() -> Option<u32> {
    Agent::gui(LABEL).running_pid()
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

/// Terminal sessions running now and whether `install` would end them.
pub fn running_sessions() -> RunningSessions {
    let count = sessiond::count_running_sessions()
        .inspect_err(|e| tracing::warn!(error = format!("{e:#}"), "cannot count running terminal sessions"))
        .ok();
    let end_on_install = Layout::current().map_or(true, |layout| sessiond::outdated(&layout.exe));
    RunningSessions { count, end_on_install }
}

/// Whether this program is the one inside `SSHRemote.app`, as opposed to a
/// bare executable such as a development build.
pub fn runs_from_app() -> bool {
    Layout::current().is_ok_and(|layout| in_app_bundle(&layout.exe))
}

fn in_app_bundle(exe: &Path) -> bool {
    exe.parent().is_some_and(|dir| dir.ends_with(APP_EXE_DIR))
}

/// Stops both services and removes their plists and sockets. The app, the
/// logs and the list of terminal sessions stay.
pub fn uninstall(_service_prefix: &[&str]) -> Result<()> {
    let layout = Layout::current()?;
    tracing::info!(plist = %layout.plist.display(), "uninstalling service");
    Agent::gui(LABEL).stop()?;
    remove_file_if_present(&layout.plist)?;
    remove_file_if_present(&layout.login_plist)?;
    remove_stale_socket(&layout.socket)?;
    remove_file_if_present(&layout.build_stamp)?;
    sessiond::uninstall()?;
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

/// Only a socket: never delete a regular file someone put at that path.
pub(super) fn remove_stale_socket(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            tracing::info!(socket = %path.display(), "removing stale socket");
            fs::remove_file(path).with_context(|| format!("remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Writes `content` to `plist`, whose directory must exist, and has it checked.
pub(super) fn write_plist(plist: &Path, content: &str, log_dir: &Path) -> Result<()> {
    fs::create_dir_all(log_dir).with_context(|| format!("create {}", log_dir.display()))?;
    fs::write(plist, content).with_context(|| format!("write {}", plist.display()))?;
    let lint = run("plutil", &["-lint".as_ref(), "-s".as_ref(), plist.as_os_str()])?;
    if !lint.status.success() {
        bail!("plutil rejected {}: {}", plist.display(), output_text(&lint));
    }
    tracing::info!(plist = %plist.display(), "wrote plist");
    Ok(())
}

/// Base name of a service's log files: `com.sshr.host` logs to
/// `sshr-host.log`, and launchd's own redirect to `sshr-host.launchd.log`.
fn log_name(label: &str) -> String {
    format!("sshr-{}", label.rsplit('.').next().unwrap_or(label))
}

/// LaunchAgent `label` that keeps `exe` running with `args`.
pub fn render_plist(label: &str, exe: &Path, args: &[&str], log_dir: &Path) -> String {
    let program: String = std::iter::once(exe.to_string_lossy().into_owned())
        .chain(args.iter().map(|a| a.to_string()))
        .map(|a| format!("\t\t<string>{}</string>\n", xml_escape(&a)))
        .collect();
    let log = xml_escape(&log_dir.join(format!("{}.launchd.log", log_name(label))).to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
{program}	</array>
	<!-- Screen capture, input injection and the login keychain only work inside the logged-in GUI session. -->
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
	<!-- The service writes its own log next to this file, which catches panics and early errors. -->
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#
    )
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

/// A LaunchAgent in the current user's GUI domain.
pub(super) struct Agent {
    label: &'static str,
    domain: String,
    target: String,
}

impl Agent {
    pub(super) fn gui(label: &'static str) -> Agent {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let domain = format!("gui/{uid}");
        Agent { label, target: format!("{domain}/{label}"), domain }
    }

    /// `None` if the job is not loaded or its state is unknown.
    fn status(&self) -> Option<Status> {
        self.query_status().ok().flatten()
    }

    /// `None` if the job is not loaded.
    fn query_status(&self) -> Result<Option<Status>> {
        let out = run("launchctl", &["print".as_ref(), self.target.as_ref()])?;
        match out.status.code() {
            Some(0) => Ok(Some(parse_status(&String::from_utf8_lossy(&out.stdout)))),
            Some(SERVICE_NOT_FOUND | DOMAIN_NOT_FOUND) => Ok(None),
            _ => bail!("launchctl print {} failed: {}", self.target, output_text(&out)),
        }
    }

    /// Whether the job is running; fails if launchd does not tell.
    pub(super) fn is_running(&self) -> Result<bool> {
        Ok(self.query_status()?.is_some_and(|status| status.running))
    }

    /// Pid of the job if it is running.
    pub(super) fn running_pid(&self) -> Option<u32> {
        self.status().filter(|status| status.running)?.pid
    }

    /// Starts a loaded job that is not running.
    pub(super) fn kickstart(&self) -> Result<()> {
        let out = run("launchctl", &["kickstart".as_ref(), self.target.as_ref()])?;
        tracing::info!(target = %self.target, status = %out.status, output = %output_text(&out), "launchctl kickstart");
        if !out.status.success() {
            bail!("launchctl kickstart {} failed: {}", self.target, output_text(&out));
        }
        Ok(())
    }

    /// Fails if launchd does not tell whether the job is loaded: its files
    /// may still be in use then.
    pub(super) fn stop(&self) -> Result<()> {
        if self.query_status()?.is_none() {
            tracing::info!(target = %self.target, "service not loaded");
            return Ok(());
        }
        let out = run("launchctl", &["bootout".as_ref(), self.target.as_ref()])?;
        tracing::info!(target = %self.target, status = %out.status, output = %output_text(&out), "launchctl bootout");
        let deadline = Instant::now() + STOP_TIMEOUT;
        while Instant::now() < deadline {
            if matches!(self.query_status(), Ok(None)) {
                tracing::info!("service unloaded");
                return Ok(());
            }
            thread::sleep(POLL);
        }
        bail!("{} is still loaded {}s after bootout", self.label, STOP_TIMEOUT.as_secs())
    }

    pub(super) fn bootstrap(&self, plist: &Path) -> Result<()> {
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
        let pid = self.running_pid()?;
        fs::symlink_metadata(socket).is_ok_and(|m| m.file_type().is_socket()).then_some(pid)
    }

    /// Waits until the job runs and listens on `socket`; `logs` tells where
    /// to look if it does not.
    pub(super) fn wait_running(&self, socket: &Path, logs: &str) -> Result<u32> {
        let label = self.label;
        let deadline = Instant::now() + START_TIMEOUT;
        while Instant::now() < deadline {
            if let Some(pid) = self.up(socket) {
                thread::sleep(STABLE_AFTER);
                if self.up(socket) == Some(pid) {
                    return Ok(pid);
                }
                bail!("{label} stopped or restarted right after starting; {logs}");
            }
            thread::sleep(POLL);
        }
        bail!("{label} did not start within {}s; {logs}", START_TIMEOUT.as_secs())
    }
}

pub(super) fn log_hint(log_dir: &Path, name: &str) -> String {
    let dir = log_dir.display();
    format!("see {dir}/{name}.log and {dir}/{name}.launchd.log")
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<Output> {
    Command::new(program).args(args).output().with_context(|| format!("run {program}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// plutil validation lives in tests/install_plist.rs: spawning processes
    /// here would race with the socket tests that check for leaked listeners.
    #[test]
    fn only_the_executable_inside_the_app_counts_as_the_app() {
        assert!(in_app_bundle(Path::new("/Applications/SSHRemote.app/Contents/MacOS/sshr")));
        assert!(in_app_bundle(Path::new("/Users/me/Applications/SSHRemote.app/Contents/MacOS/sshr")));
        for bare in ["/src/target/debug/sshr", "/src/target/release/sshr", "/src/SSHRemote.app/sshr", "/x/Other.app/Contents/MacOS/sshr"] {
            assert!(!in_app_bundle(Path::new(bare)), "{bare}");
        }
        assert!(!runs_from_app(), "a test binary is a development build");
    }

    #[test]
    fn rendered_plist_escapes_paths() {
        let plist = render_plist(LABEL, Path::new("/Apps/A & <B>.app/sshr"), &["host", "serve"], Path::new("/Users/x/Library/Logs"));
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
