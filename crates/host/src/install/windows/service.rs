//! Choosing between the system service (`system_service`) and the
//! scheduled task, and task control through `schtasks.exe`. Whether the
//! service runs is told by its pipe, which is more reliable than parsing the
//! localized output of `schtasks /Query`.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use sshr_proto::local_ipc::{self, Endpoint, LocalStream};
use sshr_proto::win_str::from_wide;
use sshr_proto::{paths, process};
use windows::core::PWSTR;
use windows::Win32::System::WindowsProgramming::GetUserNameW;

use super::{
    elevate, is_transient_location, render_task_xml, service_exe, system_service, task_name, SystemServiceNeedsAdmin,
};
use crate::install::{output_text, remove_file_if_present};
use crate::server;
use crate::windows::system_paths::{system_service_installed, SystemDirs};

/// How long an ended task may take to close its pipe.
const TASK_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// A service that crashes right after start would pass one check, so the
/// pipe must still accept connections after this long.
const STABLE_AFTER: Duration = Duration::from_secs(1);
/// Interval between checks of a pipe.
const PIPE_POLL: Duration = Duration::from_millis(200);

/// Files and names the task uses.
#[derive(Debug, Clone)]
pub struct Layout {
    /// The executable the task runs (see `service_exe`).
    pub exe: PathBuf,
    pub task_xml: PathBuf,
    pub log_dir: PathBuf,
    pub endpoint: Endpoint,
    pub build_stamp: PathBuf,
    pub task_name: String,
    pub user_sid: String,
}

impl Layout {
    pub fn current() -> Result<Layout> {
        let dirs = paths::Dirs::current().context("user directories")?;
        let current = std::env::current_exe().context("current executable")?;
        let endpoint = server::endpoint()?;
        Ok(Layout {
            exe: service_exe(&current, Path::is_file),
            task_xml: dirs.data.join("task.xml"),
            log_dir: dirs.log,
            build_stamp: server::build_stamp_path(&endpoint)?,
            endpoint,
            task_name: task_name(&user_name()?),
            user_sid: local_ipc::current_user_sid().context("user SID")?,
        })
    }
}

/// An elevated administrator installs or updates the system service and
/// then removes this user's task; an administrator with a filtered token
/// does so through one UAC prompt. A standard user gets the scheduled task.
pub fn install(service_prefix: &[&str]) -> Result<()> {
    if elevate::can_elevate()? {
        return run_elevated(service_prefix, "install");
    }
    if local_ipc::is_administrator().context("check administrator rights")? {
        system_service::install()?;
        if let Err(e) = Layout::current().and_then(|layout| remove_task(&layout)) {
            tracing::warn!(error = format!("{e:#}"), "cannot remove the scheduled task");
        }
        return Ok(());
    }
    if system_service_installed() {
        return Err(SystemServiceNeedsAdmin.into());
    }
    install_task(service_prefix)
}

/// Registers the task for the service executable and (re)starts it. The task
/// runs `<exe> <service_prefix...> serve`; `SSHRemote.exe` takes the same
/// arguments as `sshr.exe`, so the prefix carries over when it is chosen.
fn install_task(service_prefix: &[&str]) -> Result<()> {
    let layout = Layout::current()?;
    tracing::info!(exe = %layout.exe.display(), task = %layout.task_name, "installing service");
    check_install_location(&layout.exe)?;
    let task = Task { name: &layout.task_name };
    task.end();
    wait_stopped(&layout.endpoint)?;
    let args: Vec<&str> = service_prefix.iter().copied().chain(["serve"]).collect();
    write_task_xml(&layout, &args)?;
    task.create(&layout.task_xml)?;
    task.run()?;
    wait_running(|| LocalStream::connect(&layout.endpoint).is_ok(), &log_hint(&layout))?;
    tracing::info!(endpoint = %layout.endpoint, "service is running");
    Ok(())
}

/// Stops and deletes the system service when it exists (administrators
/// only), then this user's task, task file and build stamp. Logs stay.
pub fn uninstall(service_prefix: &[&str]) -> Result<()> {
    if elevate::can_elevate()? {
        return run_elevated(service_prefix, "uninstall");
    }
    let system = system_service_installed();
    let admin = local_ipc::is_administrator().context("check administrator rights")?;
    if system && admin {
        system_service::uninstall()?;
    }
    remove_task(&Layout::current()?)?;
    if system && !admin {
        bail!("本账户的计划任务已删除；本机的 SSHRemote 系统服务只有管理员账户能停止和删除。");
    }
    Ok(())
}

/// Stops this user's task and deletes it, its task file and build stamp.
fn remove_task(layout: &Layout) -> Result<()> {
    tracing::info!(task = %layout.task_name, "removing scheduled task");
    let task = Task { name: &layout.task_name };
    task.end();
    task.delete()?;
    wait_stopped(&layout.endpoint)?;
    remove_file_if_present(&layout.task_xml)?;
    remove_file_if_present(&layout.build_stamp)?;
    tracing::info!(logs = %layout.log_dir.display(), "scheduled task removed, logs kept");
    Ok(())
}

/// Runs `<exe> <service_prefix...> <command>` as administrator: only an
/// elevated process may set up the system service or register or delete a
/// task that runs elevated.
fn run_elevated(service_prefix: &[&str], command: &str) -> Result<()> {
    tracing::info!(command, "asking for administrator rights");
    let args: Vec<&str> = service_prefix.iter().copied().chain([command]).collect();
    let code = elevate::run_elevated(&args)?;
    if code != 0 {
        let hint = match SystemDirs::current() {
            Ok(dirs) if command == "install" => system_service::log_hint(&dirs),
            _ => log_hint(&Layout::current()?),
        };
        bail!("以管理员身份运行“{command}”失败（退出码 {code}）；{hint}");
    }
    Ok(())
}

/// Whether this account is an administrator, elevated or not, and so can
/// set up the system service.
pub fn account_is_admin() -> bool {
    elevate::can_elevate().unwrap_or(false) || local_ipc::is_administrator().unwrap_or(false)
}

/// Whether the host listens: on the system pipe when the system service is
/// installed, on this user's pipe otherwise.
pub fn service_running() -> bool {
    if system_service_installed() {
        return local_ipc::endpoint_exists(&local_ipc::system_host_endpoint());
    }
    server::endpoint().is_ok_and(|endpoint| local_ipc::endpoint_exists(&endpoint))
}

/// With the system service: whether this program is newer than its copy and
/// this account could update it. With the task: whether the running service
/// was started from a different copy of the executable than the one
/// `install` would register now.
pub fn service_outdated() -> bool {
    if system_service_installed() {
        return account_is_admin() && system_service::outdated();
    }
    let Ok(layout) = Layout::current() else { return false };
    let Ok(ours) = server::exe_fingerprint(&layout.exe) else { return false };
    let running = fs::read_to_string(&layout.build_stamp).unwrap_or_default();
    running.trim() != ours
}

/// Whether this user's task exists.
pub fn task_registered() -> bool {
    Layout::current().is_ok_and(|layout| Task { name: &layout.task_name }.exists())
}

/// Refuses to register a copy that will disappear.
pub(super) fn check_install_location(exe: &Path) -> Result<()> {
    if is_transient_location(exe, &std::env::temp_dir()) {
        bail!(
            "SSHRemote 正在从临时文件夹运行（{}），通常是直接在压缩包里打开的。请先安装或解压到固定位置，再从那里打开。",
            exe.display()
        );
    }
    Ok(())
}

fn write_task_xml(layout: &Layout, args: &[&str]) -> Result<()> {
    for dir in [layout.task_xml.parent(), Some(layout.log_dir.as_path())].into_iter().flatten() {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let xml = render_task_xml(&layout.exe, args, &layout.user_sid);
    // schtasks reads the file as the encoding the declaration names, UTF-16, with a BOM.
    let bytes: Vec<u8> = std::iter::once(0xFEFF_u16).chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    fs::write(&layout.task_xml, bytes).with_context(|| format!("write {}", layout.task_xml.display()))?;
    tracing::info!(file = %layout.task_xml.display(), "wrote task definition");
    Ok(())
}

fn wait_stopped(endpoint: &Endpoint) -> Result<()> {
    let deadline = Instant::now() + TASK_STOP_TIMEOUT;
    while local_ipc::endpoint_exists(endpoint) {
        if Instant::now() >= deadline {
            bail!("另一个被控服务仍在运行（{endpoint}），可能不是由计划任务启动的；请先结束它再试。");
        }
        thread::sleep(PIPE_POLL);
    }
    Ok(())
}

/// Waits until `pipe_open` succeeds and still succeeds `STABLE_AFTER` later.
/// `pipe_open` should make a real connection, so a service that listens but
/// cannot accept does not pass; the server only logs such probes at debug
/// level. `hint` says where to look when it does not.
pub(super) fn wait_running(pipe_open: impl Fn() -> bool, hint: &str) -> Result<()> {
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        if pipe_open() {
            thread::sleep(STABLE_AFTER);
            if pipe_open() {
                return Ok(());
            }
            bail!("被控服务启动后很快退出了；{hint}");
        }
        thread::sleep(PIPE_POLL);
    }
    bail!("被控服务在 {} 秒内没有启动；{hint}", START_TIMEOUT.as_secs())
}

fn log_hint(layout: &Layout) -> String {
    format!(
        "请查看日志 {}，以及“任务计划程序”里任务“{}”的历史记录",
        layout.log_dir.join(paths::HOST_LOG_FILE).display(),
        layout.task_name
    )
}

/// This user's task in the root folder of Task Scheduler.
struct Task<'a> {
    name: &'a str,
}

impl Task<'_> {
    fn exists(&self) -> bool {
        schtasks(&["/Query".as_ref(), "/TN".as_ref(), self.name.as_ref()]).is_ok_and(|out| out.status.success())
    }

    /// Ends the running instance, if any. Failures only matter through
    /// `wait_stopped`, which checks the pipe.
    fn end(&self) {
        if !self.exists() {
            tracing::info!(task = self.name, "task not registered");
            return;
        }
        match schtasks(&["/End".as_ref(), "/TN".as_ref(), self.name.as_ref()]) {
            Ok(out) => tracing::info!(task = self.name, status = %out.status, output = %output_text(&out), "schtasks /End"),
            Err(e) => tracing::warn!(task = self.name, error = %e, "schtasks /End failed"),
        }
    }

    fn create(&self, xml: &Path) -> Result<()> {
        let args = ["/Create".as_ref(), "/TN".as_ref(), self.name.as_ref(), "/XML".as_ref(), xml.as_os_str(), "/F".as_ref()];
        let out = schtasks(&args)?;
        tracing::info!(task = self.name, status = %out.status, output = %output_text(&out), "schtasks /Create");
        if !out.status.success() {
            bail!("创建计划任务“{}”失败：{}", self.name, output_text(&out));
        }
        Ok(())
    }

    fn run(&self) -> Result<()> {
        let out = schtasks(&["/Run".as_ref(), "/TN".as_ref(), self.name.as_ref()])?;
        tracing::info!(task = self.name, status = %out.status, output = %output_text(&out), "schtasks /Run");
        if !out.status.success() {
            bail!("启动计划任务“{}”失败：{}", self.name, output_text(&out));
        }
        Ok(())
    }

    fn delete(&self) -> Result<()> {
        if !self.exists() {
            return Ok(());
        }
        let out = schtasks(&["/Delete".as_ref(), "/TN".as_ref(), self.name.as_ref(), "/F".as_ref()])?;
        tracing::info!(task = self.name, status = %out.status, output = %output_text(&out), "schtasks /Delete");
        if !out.status.success() {
            bail!("删除计划任务“{}”失败：{}", self.name, output_text(&out));
        }
        Ok(())
    }
}

fn schtasks(args: &[&OsStr]) -> Result<Output> {
    let mut cmd = Command::new("schtasks.exe");
    cmd.args(args);
    process::configure_background(&mut cmd).output().context("run schtasks.exe")
}

/// Logon name of the current user.
fn user_name() -> Result<String> {
    let mut buf = [0u16; 257];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` has room for `len` UTF-16 units including the terminator.
    unsafe { GetUserNameW(Some(PWSTR(buf.as_mut_ptr())), &mut len) }.context("GetUserNameW")?;
    Ok(from_wide(&buf))
}
