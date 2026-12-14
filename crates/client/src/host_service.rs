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
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostStatus {
    pub running: bool,
    /// The service first, then the system-specific checks.
    pub checks: Vec<HostCheck>,
}

impl HostStatus {
    /// Running with every check passing.
    pub fn ready(&self) -> bool {
        self.running && self.checks.iter().all(|c| c.ok)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOp {
    Refresh,
    Enable,
    Disable,
}

#[derive(Debug, Clone)]
pub struct HostReply {
    pub status: HostStatus,
    /// Outcome of `Enable` / `Disable`: `Ok` text to show, or the error.
    pub outcome: Option<Result<String, String>>,
}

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
            let outcome = match op {
                HostOp::Refresh => restart_if_outdated(),
                HostOp::Enable => Some(platform::enable()),
                HostOp::Disable => Some(disable()),
            };
            reply(HostReply { status: query(), outcome });
        })
        .expect("spawn host operation thread");
}

fn query() -> HostStatus {
    let running = install::service_running();
    let mut checks = vec![HostCheck { name: "后台服务", ok: running, words: ("运行中", "未运行"), fix: None }];
    checks.extend(platform::checks());
    checks.push(HostCheck {
        name: "远程登录（SSH）",
        ok: install::sshd_listening(),
        words: ("已开启", "未开启"),
        fix: Some(SettingsPane::RemoteLogin),
    });
    HostStatus { running, checks }
}

/// Restarts a service that still runs a replaced copy of the app, so an
/// upgrade takes effect without the user restarting it by hand.
fn restart_if_outdated() -> Option<Result<String, String>> {
    if !install::service_running() || !install::service_outdated() {
        return None;
    }
    tracing::info!("host service runs an older build, restarting it");
    Some(
        platform::install_service()
            .map(|()| "SSHRemote 已更新，被控服务已重启为新版本。".into())
            .map_err(|e| format!("重启被控服务失败：{e:#}")),
    )
}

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

#[cfg(target_os = "macos")]
mod platform {
    use sshr_host::install;
    use sshr_host::macos::permissions;

    use super::{HostCheck, SettingsPane};
    use crate::cli::HOST_COMMAND;

    /// Permissions of this app, which the service shares since it runs the same executable.
    pub fn checks() -> Vec<HostCheck> {
        vec![
            HostCheck {
                name: "录屏与系统录音",
                ok: permissions::screen_capture_granted(),
                words: ("已允许", "未允许"),
                fix: Some(SettingsPane::ScreenRecording),
            },
            HostCheck {
                name: "辅助功能",
                ok: permissions::accessibility_trusted(),
                words: ("已允许", "未允许"),
                fix: Some(SettingsPane::Accessibility),
            },
        ]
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
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use super::HostCheck;
    use crate::cli::HOST_COMMAND;

    /// ShellExecute reports success with a value above this.
    const SHELL_EXECUTE_OK: isize = 32;

    const NOT_ON_CONSOLE: &str = "当前是远程桌面会话或 session 0";

    /// There are no permissions to grant; the service must run in the
    /// session shown on this computer's screen.
    pub fn checks() -> Vec<HostCheck> {
        let on_console = SessionState::current().on_console();
        vec![HostCheck { name: "桌面会话", ok: on_console, words: ("正常", NOT_ON_CONSOLE), fix: None }]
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
        let mut missing = Vec::new();
        if !SessionState::current().on_console() {
            missing.push("当前是远程桌面会话或 session 0，被控服务看不到这台电脑屏幕上的桌面，请在本机登录后再启用");
        }
        if !install::sshd_listening() {
            missing.push(
                "本机 SSH 服务没有运行：请在“设置 > 系统 > 可选功能”里添加“OpenSSH 服务器”，\
                 再由管理员在“服务”里把 sshd 设为自动启动并启动它",
            );
        }
        Ok(super::enabled_message(&missing))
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
    use super::*;

    #[test]
    fn enable_message_lists_remaining_problems() {
        assert!(enabled_message(&[]).contains("已启动"));
        let text = enabled_message(&["甲", "乙"]);
        assert!(text.contains("甲；乙"), "{text}");
    }

    #[test]
    fn ready_needs_service_and_every_check() {
        let check = |ok| HostCheck { name: "x", ok, words: ("好", "坏"), fix: None };
        assert!(HostStatus { running: true, checks: vec![check(true), check(true)] }.ready());
        assert!(!HostStatus { running: true, checks: vec![check(true), check(false)] }.ready());
        assert!(!HostStatus { running: false, checks: vec![check(true)] }.ready());
    }

    #[test]
    fn remote_login_links_to_the_systems_settings() {
        let url = settings_url(SettingsPane::RemoteLogin);
        let expected = if cfg!(windows) { "ms-settings:optionalfeatures" } else { "x-apple.systempreferences:" };
        assert!(url.starts_with(expected), "{url}");
    }
}
