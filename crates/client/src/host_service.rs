//! Backend of the home window's "本机被控" panel: whether this computer can be
//! controlled, and enabling or stopping the host service. Operations that
//! wait on launchctl or schtasks run on a background thread.

use std::thread;

use sshr_host::install;

use crate::cli::HOST_COMMAND;

/// One line of the panel: a condition for being controlled and its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCheck {
    pub name: &'static str,
    pub ok: bool,
    /// Text for the ok and the failing state.
    pub words: (&'static str, &'static str),
    /// Where the user can fix a failing check.
    pub fix: Option<SettingsPane>,
    /// A failing advisory check limits what a controller can do but does not
    /// keep this computer from being controlled.
    pub advisory: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostStatus {
    pub running: bool,
    /// The service first, then the system-specific checks.
    pub checks: Vec<HostCheck>,
}

impl HostStatus {
    /// Running with every check passing, advisory checks aside.
    pub fn ready(&self) -> bool {
        self.running && self.checks.iter().all(|c| c.ok || c.advisory)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOp {
    /// Queries the status, and updates an outdated service unless terminal
    /// sessions are running.
    Refresh,
    /// Updates the service whatever is running; the user agreed to it.
    Update,
    /// `confirmed` once the user agreed to it despite running sessions.
    Enable { confirmed: bool },
    /// `confirmed` as for `Enable`.
    Disable { confirmed: bool },
}

/// Question to the user before the services restart or stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPrompt {
    pub text: String,
    /// What to run if the user agrees.
    pub confirm: HostOp,
}

#[derive(Debug, Clone)]
pub struct HostReply {
    pub status: HostStatus,
    /// Outcome of an operation that changed the service: `Ok` text to show,
    /// or the error.
    pub outcome: Option<Result<String, String>>,
    /// Set if the operation was held back until the user agrees.
    pub prompt: Option<SessionPrompt>,
}

/// How far an operation got.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    NothingToDo,
    Done(Result<String, String>),
    Ask(SessionPrompt),
}

/// Name of the line for the background service.
const SERVICE_CHECK: &str = "后台服务";

/// System settings the panel links to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPane {
    #[cfg_attr(windows, allow(dead_code))]
    ScreenRecording,
    #[cfg_attr(windows, allow(dead_code))]
    Accessibility,
    /// Remote Login on macOS; optional features (OpenSSH Server) on Windows.
    RemoteLogin,
}

/// Runs `op` on a thread and passes the result to `reply`.
pub fn spawn(op: HostOp, reply: impl FnOnce(HostReply) + Send + 'static) {
    thread::Builder::new()
        .name("sshr-host-op".into())
        .spawn(move || {
            let (outcome, prompt) = match run(op) {
                Step::NothingToDo => (None, None),
                Step::Done(outcome) => (Some(outcome), None),
                Step::Ask(prompt) => (None, Some(prompt)),
            };
            reply(HostReply { status: query(), outcome, prompt });
        })
        .expect("spawn host operation thread");
}

fn run(op: HostOp) -> Step {
    match op {
        HostOp::Refresh if !update_due() => Step::NothingToDo,
        HostOp::Refresh => unless_sessions_run(install::running_sessions().notice(), HostOp::Update, update_service),
        HostOp::Update => Step::Done(update_service()),
        HostOp::Enable { confirmed: false } => {
            unless_sessions_run(install::running_sessions().notice(), HostOp::Enable { confirmed: true }, platform::enable)
        }
        HostOp::Enable { confirmed: true } => Step::Done(platform::enable()),
        HostOp::Disable { confirmed: false } => {
            unless_sessions_run(install::running_sessions().stop_notice(), HostOp::Disable { confirmed: true }, disable)
        }
        HostOp::Disable { confirmed: true } => Step::Done(disable()),
    }
}

/// Runs `change`, or asks first if there is a `notice` because terminal
/// sessions are running or that cannot be ruled out; `confirm` is the
/// operation that skips the question.
fn unless_sessions_run(
    notice: Option<String>,
    confirm: HostOp,
    change: impl FnOnce() -> Result<String, String>,
) -> Step {
    match notice {
        Some(text) => {
            tracing::info!(notice = text, ?confirm, "asking before restarting or stopping the services");
            Step::Ask(SessionPrompt { text, confirm })
        }
        None => Step::Done(change()),
    }
}

fn query() -> HostStatus {
    let running = install::service_running();
    let service = HostCheck { name: platform::service_check_name(), ok: running, words: ("运行中", "未运行"), fix: None, advisory: false };
    let mut checks = vec![service];
    checks.extend(platform::checks());
    checks.push(HostCheck {
        name: "远程登录（SSH）",
        ok: install::sshd_listening(),
        words: ("已开启", "未开启"),
        fix: Some(SettingsPane::RemoteLogin),
        advisory: false,
    });
    HostStatus { running, checks }
}

/// Whether the service still runs a replaced copy of the app and should be
/// restarted, so an upgrade takes effect without the user restarting it by
/// hand. A development build leaves the service alone: it would replace the
/// installed app's service and lacks its permissions.
fn update_due() -> bool {
    if !platform::may_update_service() {
        tracing::debug!("not running from the installed app, host service left as it is");
        return false;
    }
    if !install::service_running() || !install::service_outdated() {
        return false;
    }
    // Updating may show a UAC prompt, and the window refreshes whenever it
    // regains focus, so a declined prompt must not come back at once.
    #[cfg(windows)]
    if UPDATE_TRIED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!("host service is outdated, update already tried in this run");
        return false;
    }
    tracing::info!("host service runs an older build");
    true
}

fn update_service() -> Result<String, String> {
    platform::install_service()
        .map(|()| "SSHRemote 已更新，被控服务已重启为新版本。".into())
        .map_err(|e| format!("重启被控服务失败：{e:#}"))
}

/// Whether this run already tried to update an outdated service.
#[cfg(windows)]
static UPDATE_TRIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn disable() -> Result<String, String> {
    install::uninstall(&[HOST_COMMAND]).map_err(|e| format!("停止被控服务失败：{e:#}"))?;
    Ok("被控服务已停止，其他电脑不能再连接本机。".into())
}

pub fn open_settings(pane: SettingsPane) {
    let url = settings_url(pane);
    if let Err(e) = platform::open_url(url) {
        tracing::warn!(url, error = %e, "cannot open system settings");
    }
}

fn settings_url(pane: SettingsPane) -> &'static str {
    match pane {
        SettingsPane::ScreenRecording => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
        SettingsPane::Accessibility => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        SettingsPane::RemoteLogin if cfg!(windows) => "ms-settings:optionalfeatures",
        SettingsPane::RemoteLogin => "x-apple.systempreferences:com.apple.Sharing-Settings.extension",
    }
}

/// Text for the result of enabling, given what still keeps this computer
/// from being controlled.
fn enabled_message(missing: &[&str]) -> String {
    if missing.is_empty() {
        return "被控服务已启动，可以从其他电脑连接本机。".into();
    }
    format!("服务已启动，但还有问题：{}", missing.join("；"))
}

/// What the system service adds over the scheduled task, and its limit.
#[cfg_attr(not(windows), allow(dead_code))]
const SYSTEM_SERVICE_NOTE: &str = "锁屏、UAC 和登录界面也能远程操作；注销或切换用户时连接会断开，需要重新连接。";

/// The scheduled task runs as this account, which cannot reach the lock
/// screen or UAC prompts unless it is an administrator.
#[cfg_attr(not(windows), allow(dead_code))]
const NOT_ADMIN_NOTE: &str = "当前账户不是管理员：锁屏、UAC 和登录界面无法远程操作";

/// Text for the result of enabling on Windows: `enabled_message` and what
/// the way the host runs means for the controller.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_enabled_message(system_service: bool, admin: bool, missing: &[&str]) -> String {
    let text = enabled_message(missing);
    let note = match (system_service, admin) {
        (true, _) => SYSTEM_SERVICE_NOTE.to_string(),
        (false, false) => format!("{NOT_ADMIN_NOTE}。"),
        (false, true) => return text,
    };
    let separator = if text.ends_with('。') { "" } else { "。" };
    format!("{text}{separator}{note}")
}

#[cfg(target_os = "macos")]
mod platform {
    use sshr_host::install;
    use sshr_host::macos::permissions;

    use super::{HostCheck, SettingsPane};
    use crate::cli::HOST_COMMAND;

    /// Name of the line for the service itself.
    pub fn service_check_name() -> &'static str {
        super::SERVICE_CHECK
    }

    /// Permissions of this app, which the service shares since it runs the same executable.
    pub fn checks() -> Vec<HostCheck> {
        vec![
            HostCheck {
                name: "录屏与系统录音",
                ok: permissions::screen_capture_granted(),
                words: ("已允许", "未允许"),
                fix: Some(SettingsPane::ScreenRecording),
                advisory: false,
            },
            HostCheck {
                name: "辅助功能",
                ok: permissions::accessibility_trusted(),
                words: ("已允许", "未允许"),
                fix: Some(SettingsPane::Accessibility),
                advisory: false,
            },
        ]
    }

    /// Whether this program may replace the running service by itself.
    pub fn may_update_service() -> bool {
        install::runs_from_app()
    }

    pub fn install_service() -> anyhow::Result<()> {
        let pid = install::install(&[HOST_COMMAND])?;
        tracing::info!(pid, "host service (re)started from the home window");
        Ok(())
    }

    /// Installs and (re)starts the service, then asks for missing permissions.
    pub fn enable() -> Result<String, String> {
        install_service().map_err(|e| format!("启动被控服务失败：{e:#}"))?;
        let mut missing = Vec::new();
        if !permissions::screen_capture_granted() && !permissions::request_screen_capture() {
            missing.push("录屏与系统录音");
        }
        if !permissions::accessibility_trusted() && !permissions::request_accessibility() {
            missing.push("辅助功能");
        }
        Ok(missing_permissions_message(&missing))
    }

    fn missing_permissions_message(missing: &[&str]) -> String {
        if missing.is_empty() {
            return super::enabled_message(&[]);
        }
        format!(
            "服务已启动，但还缺少权限：{}。请在系统设置里打开 SSHRemote 的对应权限，然后点“重启被控服务”让权限生效。",
            missing.join("、")
        )
    }

    pub fn open_url(url: &str) -> std::io::Result<()> {
        std::process::Command::new("open").arg(url).spawn().map(drop)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn development_build_leaves_the_service_alone() {
            assert!(!may_update_service());
            assert!(!crate::host_service::update_due());
        }

        #[test]
        fn enable_message_lists_missing_permissions() {
            assert!(missing_permissions_message(&[]).contains("已启动"));
            let text = missing_permissions_message(&["录屏与系统录音", "辅助功能"]);
            assert!(text.contains("录屏与系统录音、辅助功能"), "{text}");
        }
    }
}

#[cfg(windows)]
mod platform {
    use sshr_host::install;
    use sshr_host::windows::session::SessionState;
    use sshr_host::windows::system_paths::system_service_installed;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use super::{HostCheck, NOT_ADMIN_NOTE};
    use crate::cli::HOST_COMMAND;

    /// ShellExecute reports success with a value above this.
    const SHELL_EXECUTE_OK: isize = 32;

    const NOT_ON_CONSOLE: &str = "当前是远程桌面会话或 session 0";

    const SYSTEM_SERVICE_CHECK: &str = "系统服务";

    /// Name of the line for the service itself: the system service when it
    /// is installed, the scheduled task otherwise.
    pub fn service_check_name() -> &'static str {
        if system_service_installed() {
            SYSTEM_SERVICE_CHECK
        } else {
            super::SERVICE_CHECK
        }
    }

    /// There are no permissions to grant. The system service follows the
    /// console by itself, and its state is the service line; the task must
    /// run in the session shown on this computer's screen, and reaches the
    /// lock screen and UAC prompts only for an administrator.
    pub fn checks() -> Vec<HostCheck> {
        if system_service_installed() {
            return Vec::new();
        }
        let on_console = SessionState::current().on_console();
        let mut checks =
            vec![HostCheck { name: "桌面会话", ok: on_console, words: ("正常", NOT_ON_CONSOLE), fix: None, advisory: false }];
        if !install::account_is_admin() {
            checks.push(HostCheck { name: "锁屏与 UAC", ok: false, words: ("可远程操作", NOT_ADMIN_NOTE), fix: None, advisory: true });
        }
        checks
    }

    /// Whether this program may replace the running service by itself. There
    /// is no app bundle to tell an installed copy by.
    pub fn may_update_service() -> bool {
        true
    }

    pub fn install_service() -> anyhow::Result<()> {
        install::install(&[HOST_COMMAND])?;
        tracing::info!("host service (re)started from the home window");
        Ok(())
    }

    /// Registers and starts the service, then reports what still keeps other
    /// computers from connecting.
    pub fn enable() -> Result<String, String> {
        install_service().map_err(|e| format!("启动被控服务失败：{e:#}"))?;
        let system_service = system_service_installed();
        let mut missing = Vec::new();
        if !system_service && !SessionState::current().on_console() {
            missing.push("当前是远程桌面会话或 session 0，被控服务看不到这台电脑屏幕上的桌面，请在本机登录后再启用");
        }
        if !install::sshd_listening() {
            missing.push(
                "本机 SSH 服务没有运行：请在“设置 > 系统 > 可选功能”里添加“OpenSSH 服务器”，\
                 再由管理员在“服务”里把 sshd 设为自动启动并启动它",
            );
        }
        Ok(super::windows_enabled_message(system_service, install::account_is_admin(), &missing))
    }

    pub fn open_url(url: &str) -> std::io::Result<()> {
        let url = HSTRING::from(url);
        // SAFETY: valid NUL-terminated strings that outlive the call.
        let result = unsafe { ShellExecuteW(None, &HSTRING::from("open"), &url, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
        if result.0 as isize > SHELL_EXECUTE_OK {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("ShellExecuteW returned {}", result.0 as isize)))
        }
    }
}

#[cfg(test)]
mod tests {
    use sshr_host::install::RunningSessions;

    use super::*;

    /// Whether the services were changed, and the question asked if not.
    fn restart_with(count: Option<usize>, confirm: HostOp) -> (bool, Option<SessionPrompt>) {
        let sessions = RunningSessions { count, end_on_install: true };
        let notice = match confirm {
            HostOp::Disable { .. } => sessions.stop_notice(),
            _ => sessions.notice(),
        };
        let mut restarted = false;
        let step = unless_sessions_run(notice, confirm, || {
            restarted = true;
            Ok("done".into())
        });
        match step {
            Step::Ask(prompt) => (restarted, Some(prompt)),
            step => {
                assert_eq!(step, Step::Done(Ok("done".into())));
                (restarted, None)
            }
        }
    }

    #[test]
    fn running_or_unknown_sessions_hold_back_a_restart_or_stop() {
        for confirm in [HostOp::Update, HostOp::Enable { confirmed: true }, HostOp::Disable { confirmed: true }] {
            assert_eq!(restart_with(Some(0), confirm), (true, None));
            let (restarted, prompt) = restart_with(Some(2), confirm);
            let prompt = prompt.expect("asks first");
            assert!(!restarted);
            assert!(prompt.text.contains("有 2 个终端会话正在运行"), "{}", prompt.text);
            assert_eq!(prompt.confirm, confirm);
            let (restarted, prompt) = restart_with(None, confirm);
            assert!(!restarted && prompt.is_some(), "an unknown count is not zero");
        }
    }

    #[test]
    fn enable_message_lists_remaining_problems() {
        assert!(enabled_message(&[]).contains("已启动"));
        let text = enabled_message(&["甲", "乙"]);
        assert!(text.contains("甲；乙"), "{text}");
    }

    #[test]
    fn ready_needs_service_and_every_check() {
        let check = |ok| HostCheck { name: "x", ok, words: ("好", "坏"), fix: None, advisory: false };
        assert!(HostStatus { running: true, checks: vec![check(true), check(true)] }.ready());
        assert!(!HostStatus { running: true, checks: vec![check(true), check(false)] }.ready());
        assert!(!HostStatus { running: false, checks: vec![check(true)] }.ready());
        let advisory = HostCheck { advisory: true, ..check(false) };
        assert!(HostStatus { running: true, checks: vec![check(true), advisory.clone()] }.ready());
        assert!(!HostStatus { running: false, checks: vec![advisory] }.ready());
    }

    #[test]
    fn windows_enable_message_tells_what_the_controller_can_reach() {
        let service = windows_enabled_message(true, true, &[]);
        assert!(service.starts_with("被控服务已启动，可以从其他电脑连接本机。锁屏、UAC 和登录界面也能远程操作"), "{service}");
        assert!(service.contains("注销或切换用户时连接会断开"), "{service}");
        let task_admin = windows_enabled_message(false, true, &[]);
        assert_eq!(task_admin, enabled_message(&[]));
        let task_user = windows_enabled_message(false, false, &["甲"]);
        assert_eq!(task_user, "服务已启动，但还有问题：甲。当前账户不是管理员：锁屏、UAC 和登录界面无法远程操作。");
    }

    #[test]
    fn remote_login_links_to_the_systems_settings() {
        let url = settings_url(SettingsPane::RemoteLogin);
        let expected = if cfg!(windows) { "ms-settings:optionalfeatures" } else { "x-apple.systempreferences:" };
        assert!(url.starts_with(expected), "{url}");
    }
}
