//! LaunchAgent of the terminal session service, `com.sshr.sessiond`.
//!
//! Unlike the host service it starts at login, so sessions can be reached
//! after a restart without opening the app. Restarting it ends the sessions
//! it runs, so it is left alone unless the app moved or its executable changed.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sshr_proto::local_ipc::Endpoint;
use sshr_proto::paths;

use super::macos::{log_hint, remove_stale_socket, render_plist, write_plist, Agent};
use super::remove_file_if_present;
use crate::term::{daemon, query};

pub const LABEL: &str = "com.sshr.sessiond";

/// Subcommand the agent runs.
const SUBCOMMAND: &str = "sessiond";

/// Location of the LaunchAgent under a home directory.
pub fn plist_path(home: &Path) -> PathBuf {
    home.join(format!("Library/LaunchAgents/{LABEL}.plist"))
}

/// The plist for `exe`, reached through `service_prefix`.
pub fn plist(exe: &Path, service_prefix: &[&str], log_dir: &Path) -> String {
    let args: Vec<&str> = service_prefix.iter().copied().chain([SUBCOMMAND]).collect();
    render_plist(LABEL, exe, &args, log_dir)
}

/// Sets up and starts the service unless this build already runs.
pub(super) fn install(exe: &Path, service_prefix: &[&str]) -> Result<()> {
    let home = paths::home_dir().context("home directory")?;
    let log_dir = paths::log_dir().context("log directory")?;
    let endpoint = daemon::endpoint()?;
    let path = plist_path(&home);
    let content = plist(exe, service_prefix, &log_dir);
    let agent = Agent::gui(LABEL);
    let current = agent.running_pid().filter(|_| !outdated(exe));
    if let Some(pid) = current.filter(|_| fs::read_to_string(&path).is_ok_and(|old| old == content)) {
        tracing::info!(pid, "session service is current, left running");
        return Ok(());
    }
    let dir = path.parent().context("plist has no directory")?;
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    if let Some(pid) = current {
        tracing::info!(pid, "session service is current, only its plist is replaced");
        return write_plist(&path, &content, &log_dir);
    }
    agent.stop()?;
    remove_stale_socket(endpoint.path())?;
    write_plist(&path, &content, &log_dir)?;
    agent.bootstrap(&path)?;
    let pid = agent.wait_running(endpoint.path(), &log_hint(&log_dir, "sshr-sessiond"))?;
    tracing::info!(pid, plist = %path.display(), "session service is running");
    Ok(())
}

pub(super) fn uninstall() -> Result<()> {
    let endpoint = daemon::endpoint()?;
    Agent::gui(LABEL).stop()?;
    remove_file_if_present(&plist_path(&paths::home_dir().context("home directory")?))?;
    remove_stale_socket(endpoint.path())?;
    remove_file_if_present(&daemon::build_stamp_path(&endpoint))?;
    tracing::info!("session service uninstalled");
    Ok(())
}

/// Pid of the running service.
pub fn running_pid() -> Option<u32> {
    Agent::gui(LABEL).running_pid()
}

/// Starts the installed service if it is not running. Does nothing where it
/// is not installed.
pub fn kickstart() -> Result<()> {
    if !plist_path(&paths::home_dir().context("home directory")?).is_file() {
        tracing::info!("session service not installed");
        return Ok(());
    }
    Agent::gui(LABEL).kickstart()
}

/// Number of sessions running in the service; none if it is not running.
/// Fails if the running service does not tell.
pub(super) fn count_running_sessions() -> Result<usize> {
    if !Agent::gui(LABEL).is_running()? {
        return Ok(0);
    }
    query::running_sessions(&daemon::endpoint()?)
}

/// Whether the service was started from another path or build than `exe`.
pub(super) fn outdated(exe: &Path) -> bool {
    daemon::endpoint().is_ok_and(|endpoint| runs_other_build(&endpoint, exe))
}

/// Whether the service on `endpoint` was started from anything but the file
/// that is at `exe` now.
pub fn runs_other_build(endpoint: &Endpoint, exe: &Path) -> bool {
    let recorded = fs::read_to_string(daemon::build_stamp_path(endpoint)).unwrap_or_default();
    daemon::build_stamp(exe).map_or(true, |current| current != recorded)
}
