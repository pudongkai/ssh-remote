//! The system service `SSHRemoteHost`: a copy of `sshr.exe` in
//! `%ProgramFiles%\SSHRemote`, which only administrators can change, runs
//! `host service` as LocalSystem (see `crate::windows::service`). Installing,
//! updating and removing it needs an elevated administrator.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use sshr_proto::local_ipc::{self, LocalStream};
use sshr_proto::paths::{HOST_LOG_FILE, WINDOWS_CONSOLE_EXE};
use sshr_proto::process;
use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl, ServiceFailureActions,
    ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use super::service::{check_install_location, wait_running};
use super::{file_in_use, system_service_args, version_args, version_in_output, version_newer};
use crate::install::output_text;
use crate::windows::service::SERVICE_LOG_FILE;
use crate::windows::system_paths::{is_missing_service, prepare_system_dirs, SystemDirs, SERVICE_NAME};

const DISPLAY_NAME: &str = "SSHRemote Host";
const DESCRIPTION: &str =
    "SSHRemote 被控端：让本机管理员账户通过 SSH 远程查看和操作这台电脑，包括锁屏、UAC 和登录界面。";
/// How long the service may take to finish starting, and then to stop, so
/// its executable can be replaced.
const SERVICE_STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a replaced or removed executable may stay in use after the
/// service stopped, while its worker process is ending.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);
/// Interval between queries of the service state or retries of a file in use.
const SCM_POLL: Duration = Duration::from_millis(200);
/// Account the service runs as; `change_config` keeps the old account when
/// none is given, so it is always named.
const SERVICE_ACCOUNT: &str = "LocalSystem";
/// The service control manager restarts a failed service after this long.
const RESTART_DELAY: Duration = Duration::from_secs(60);
/// The failure count starts over after a day without failures.
const FAILURE_RESET: Duration = Duration::from_secs(24 * 60 * 60);
/// `ERROR_SERVICE_CANNOT_ACCEPT_CTRL` (stopping already) and
/// `ERROR_SERVICE_NOT_ACTIVE` (stopped already).
const STOP_NOT_NEEDED: [i32; 2] = [1061, 1062];

/// Copies `sshr.exe` from this program's folder to Program Files, registers
/// or updates the service and (re)starts it. When that fails after a running
/// service was stopped, the service is started again, with whichever copy
/// is in place, before the error is returned.
pub fn install() -> Result<()> {
    let source = copy_source()?;
    check_install_location(&source)?;
    let dirs = SystemDirs::current().context("system directories")?;
    tracing::info!(source = %source.display(), target = %dirs.install.display(), "installing system service");
    let access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
    let manager = ServiceManager::local_computer(None::<&str>, access).context("open the service control manager")?;
    let previous = open(&manager, ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::START)?;
    let was_running = match &previous {
        Some(service) => stop(service)?,
        None => false,
    };
    let result = replace_and_start(&manager, &source, &dirs);
    if let (Err(e), Some(service), true) = (&result, &previous, was_running) {
        tracing::warn!(error = format!("{e:#}"), "update failed, starting the system service again");
        restart_previous(service);
    }
    result
}

/// Copies the executable, prepares the directories, registers the service
/// and starts it, waiting until its pipe accepts connections.
fn replace_and_start(manager: &ServiceManager, source: &Path, dirs: &SystemDirs) -> Result<()> {
    let exe = copy_exe(source, &dirs.install)?;
    prepare_system_dirs(dirs)?;
    let service = register(manager, &exe)?;
    service.start(&[] as &[&OsStr]).context("start the system service")?;
    tracing::info!(service = SERVICE_NAME, "system service started");
    let endpoint = local_ipc::system_host_endpoint();
    wait_running(|| LocalStream::connect_system(&endpoint).is_ok(), &log_hint(dirs))?;
    tracing::info!(%endpoint, "system service is running");
    Ok(())
}

/// Starts the service stopped by a failed update unless it runs already.
/// Failures are only logged: the update's own error is what gets reported.
fn restart_previous(service: &Service) {
    match service.query_status().map(|status| status.current_state) {
        Ok(ServiceState::Stopped) => match service.start(&[] as &[&OsStr]) {
            Ok(()) => tracing::info!(service = SERVICE_NAME, "system service started again after the failed update"),
            Err(e) => tracing::error!(service = SERVICE_NAME, error = %e, "cannot start the system service again"),
        },
        Ok(state) => tracing::info!(service = SERVICE_NAME, ?state, "system service not stopped, leaving it"),
        Err(e) => tracing::error!(service = SERVICE_NAME, error = %e, "cannot query the system service"),
    }
}

/// Stops and deletes the service and removes its copy in Program Files. Logs stay.
pub fn uninstall() -> Result<()> {
    let manager =
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).context("open the service control manager")?;
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    if let Some(service) = open(&manager, access)? {
        stop(&service)?;
        service.delete().context("delete the system service")?;
        tracing::info!(service = SERVICE_NAME, "system service deleted");
    }
    let dirs = SystemDirs::current().context("system directories")?;
    retry_while_in_use(|| match fs::remove_dir_all(&dirs.install) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    })
    .with_context(|| format!("remove {}", dirs.install.display()))?;
    tracing::info!(dir = %dirs.install.display(), logs = %dirs.log.display(), "removed the service executable, logs kept");
    Ok(())
}

/// State of the service; `None` when it is not installed.
pub fn state() -> Result<Option<ServiceState>> {
    let manager =
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).context("open the service control manager")?;
    let Some(service) = open(&manager, ServiceAccess::QUERY_STATUS)? else { return Ok(None) };
    Ok(Some(service.query_status().context("query the system service")?.current_state))
}

/// The copy of `sshr.exe` the service runs.
pub fn installed_exe() -> Result<PathBuf> {
    Ok(SystemDirs::current().context("system directories")?.install.join(WINDOWS_CONSOLE_EXE))
}

/// Version of the copy the service runs, from its `host --version`.
pub fn installed_version() -> Result<String> {
    let exe = installed_exe()?;
    let mut cmd = Command::new(&exe);
    cmd.args(version_args());
    let out = process::configure_background(&mut cmd).output().with_context(|| format!("run {}", exe.display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match version_in_output(&text) {
        Some(version) if out.status.success() => Ok(version.to_string()),
        _ => bail!("{} printed no version ({}): {}", exe.display(), out.status, output_text(&out)),
    }
}

/// Whether this program is newer than the copy the service runs. Only a
/// newer version replaces it, so accounts with different versions of the
/// app do not keep replacing each other's copy.
pub fn outdated() -> bool {
    let ours = env!("CARGO_PKG_VERSION");
    match installed_version() {
        Ok(installed) => {
            let newer = version_newer(ours, &installed);
            tracing::info!(ours, installed, newer, "system service version");
            newer
        }
        Err(e) => {
            tracing::warn!(error = format!("{e:#}"), "cannot tell the system service's version");
            false
        }
    }
}

/// Where to look when the service does not come up.
pub fn log_hint(dirs: &SystemDirs) -> String {
    format!(
        "请查看日志 {} 和 {}",
        dirs.log.join(SERVICE_LOG_FILE).display(),
        dirs.log.join(HOST_LOG_FILE).display()
    )
}

/// `sshr.exe` next to this program, also when it runs as `SSHRemote.exe`:
/// the service needs the console executable.
fn copy_source() -> Result<PathBuf> {
    let current = std::env::current_exe().context("current executable")?;
    let source = current.with_file_name(WINDOWS_CONSOLE_EXE);
    if !source.is_file() {
        bail!("找不到 {}，请重新安装 SSHRemote。", source.display());
    }
    Ok(source)
}

/// The service, or `None` when it does not exist.
fn open(manager: &ServiceManager, access: ServiceAccess) -> Result<Option<Service>> {
    match manager.open_service(SERVICE_NAME, access) {
        Ok(service) => Ok(Some(service)),
        Err(e) if is_missing_service(&e) => Ok(None),
        Err(e) => Err(e).context("open the system service"),
    }
}

/// Stops the service and waits until the service control manager reports
/// it stopped, so its executable is no longer in use. A service still
/// starting cannot take the stop request, so that is waited out first.
/// Returns whether it was not stopped already.
fn stop(service: &Service) -> Result<bool> {
    let state = wait_until(service, |s| s != ServiceState::StartPending)?;
    if state == ServiceState::Stopped {
        return Ok(false);
    }
    match service.stop() {
        Ok(_) => tracing::info!(service = SERVICE_NAME, ?state, "stopping system service"),
        Err(windows_service::Error::Winapi(e)) if e.raw_os_error().is_some_and(|c| STOP_NOT_NEEDED.contains(&c)) => {
            tracing::info!(service = SERVICE_NAME, error = %e, "system service not accepting stop")
        }
        Err(e) => return Err(e).context("stop the system service"),
    }
    // The service may still report Running right after the request, so wait for
    // Stopped itself rather than for the end of StopPending.
    let state = wait_until(service, |s| s == ServiceState::Stopped)?;
    if state != ServiceState::Stopped {
        bail!("系统服务 {SERVICE_NAME} 在 {} 秒内没有停止（状态 {state:?}），请稍后再试。", SERVICE_STOP_TIMEOUT.as_secs());
    }
    tracing::info!(service = SERVICE_NAME, "system service stopped");
    Ok(true)
}

/// Queries the service until `done` holds for its state or
/// `SERVICE_STOP_TIMEOUT` passed, and returns the last state.
fn wait_until(service: &Service, done: impl Fn(ServiceState) -> bool) -> Result<ServiceState> {
    let deadline = Instant::now() + SERVICE_STOP_TIMEOUT;
    loop {
        let state = service.query_status().context("query the system service")?.current_state;
        if done(state) || Instant::now() >= deadline {
            return Ok(state);
        }
        thread::sleep(SCM_POLL);
    }
}

/// Copies `source` into `dir` under a temporary name, then renames it over
/// `sshr.exe`, so the service never sees a half-written file.
fn copy_exe(source: &Path, dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let target = dir.join(WINDOWS_CONSOLE_EXE);
    let temp = dir.join(format!("{WINDOWS_CONSOLE_EXE}.new"));
    fs::copy(source, &temp).with_context(|| format!("copy {} to {}", source.display(), temp.display()))?;
    retry_while_in_use(|| fs::rename(&temp, &target)).with_context(|| format!("replace {}", target.display()))?;
    tracing::info!(exe = %target.display(), "copied the service executable");
    Ok(target)
}

/// Runs `op` until it succeeds or `RELEASE_TIMEOUT` passed: a stopped
/// service's worker may hold its executable for a moment longer.
fn retry_while_in_use(mut op: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let deadline = Instant::now() + RELEASE_TIMEOUT;
    loop {
        match op() {
            Err(e) if file_in_use(&e) && Instant::now() < deadline => {
                tracing::debug!(error = %e, "file in use, retrying");
                thread::sleep(SCM_POLL);
            }
            result => return result,
        }
    }
}

/// Creates the service or updates its configuration: its own process,
/// started at boot as LocalSystem, restarted a minute after a failure.
fn register(manager: &ServiceManager, exe: &Path) -> Result<Service> {
    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: DISPLAY_NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.to_path_buf(),
        launch_arguments: system_service_args().into_iter().map(OsString::from).collect(),
        dependencies: Vec::new(),
        account_name: Some(SERVICE_ACCOUNT.into()),
        // LocalSystem has no password; an empty one is what the service control manager expects.
        account_password: Some(OsString::new()),
    };
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::CHANGE_CONFIG;
    let service = match open(manager, access)? {
        Some(service) => {
            service.change_config(&info).context("update the system service")?;
            tracing::info!(service = SERVICE_NAME, exe = %exe.display(), "system service updated");
            service
        }
        None => {
            let service = manager.create_service(&info, access).context("create the system service")?;
            tracing::info!(service = SERVICE_NAME, exe = %exe.display(), "system service created");
            service
        }
    };
    service.set_description(DESCRIPTION).context("set the service description")?;
    let restart = ServiceAction { action_type: ServiceActionType::Restart, delay: RESTART_DELAY };
    let actions = ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(FAILURE_RESET),
        reboot_msg: None,
        command: None,
        actions: Some(vec![restart.clone(), restart.clone(), restart]),
    };
    service.update_failure_actions(actions).context("set the service recovery actions")?;
    Ok(service)
}
