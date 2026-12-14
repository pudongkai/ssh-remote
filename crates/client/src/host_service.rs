//! Backend of the home window's "本机被控" panel: whether this computer can be
//! controlled, and enabling or stopping the host service. Operations that
//! wait on launchctl run on a background thread.

use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::Duration;

/// sshd answering locally means Remote Login is on.
const SSH_PROBE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HostStatus {
    pub running: bool,
    /// Permissions of this app, which the service shares since it runs the same executable.
    pub screen: bool,
    pub accessibility: bool,
    pub remote_login: bool,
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

/// System Settings panes the panel links to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPane {
    ScreenRecording,
    Accessibility,
    RemoteLogin,
}

/// Runs `op` on a thread and passes the result to `reply`.
pub fn spawn(op: HostOp, reply: impl FnOnce(HostReply) + Send + 'static) {
    thread::Builder::new()
        .name("sshr-host-op".into())
        .spawn(move || {
            let outcome = match op {
                HostOp::Refresh => platform::restart_if_outdated(),
                HostOp::Enable => Some(platform::enable()),
                HostOp::Disable => Some(platform::disable()),
            };
            reply(HostReply { status: query(), outcome });
        })
        .expect("spawn host operation thread");
}

fn query() -> HostStatus {
    let (running, screen, accessibility) = platform::state();
    let ssh = SocketAddr::from(([127, 0, 0, 1], 22));
    HostStatus { running, screen, accessibility, remote_login: TcpStream::connect_timeout(&ssh, SSH_PROBE).is_ok() }
}

pub fn open_settings(pane: SettingsPane) {
    let url = match pane {
        SettingsPane::ScreenRecording => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
        SettingsPane::Accessibility => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        SettingsPane::RemoteLogin => "x-apple.systempreferences:com.apple.Sharing-Settings.extension",
    };
    if let Err(e) = std::process::Command::new("open").arg(url).spawn() {
        tracing::warn!(url, error = %e, "cannot open System Settings");
    }
}

/// Text for the result of enabling, given which permissions are still missing.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn enabled_message(missing: &[&str]) -> String {
    if missing.is_empty() {
        return "被控服务已启动，可以从其他电脑连接本机。".into();
    }
    format!(
        "服务已启动，但还缺少权限：{}。请在系统设置里打开 SSHRemote 的对应权限，然后点“重启被控服务”让权限生效。",
        missing.join("、")
    )
}

#[cfg(target_os = "macos")]
mod platform {
    use sshr_host::install;
    use sshr_host::macos::permissions;

    use crate::cli::HOST_COMMAND;

    pub fn state() -> (bool, bool, bool) {
        (install::service_running(), permissions::screen_capture_granted(), permissions::accessibility_trusted())
    }

    /// Restarts a service that still runs a replaced copy of the app, so an
    /// upgrade takes effect without the user restarting it by hand.
    pub fn restart_if_outdated() -> Option<Result<String, String>> {
        if !install::service_running() || !install::service_outdated() {
            return None;
        }
        tracing::info!("host service runs an older build, restarting it");
        Some(
            install::install(&[HOST_COMMAND])
                .map(|_| "SSHRemote 已更新，被控服务已重启为新版本。".into())
                .map_err(|e| format!("重启被控服务失败：{e:#}")),
        )
    }

    /// Installs and (re)starts the service, then asks for missing permissions.
    pub fn enable() -> Result<String, String> {
        let pid = install::install(&[HOST_COMMAND]).map_err(|e| format!("启动被控服务失败：{e:#}"))?;
        tracing::info!(pid, "host service enabled from the home window");
        let mut missing = Vec::new();
        if !permissions::screen_capture_granted() && !permissions::request_screen_capture() {
            missing.push("录屏与系统录音");
        }
        if !permissions::accessibility_trusted() && !permissions::request_accessibility() {
            missing.push("辅助功能");
        }
        Ok(super::enabled_message(&missing))
    }

    pub fn disable() -> Result<String, String> {
        install::uninstall().map_err(|e| format!("停止被控服务失败：{e:#}"))?;
        Ok("被控服务已停止，其他电脑不能再连接本机。".into())
    }
}

/// Windows (and other systems) get host control in a later version.
#[cfg(not(target_os = "macos"))]
mod platform {
    const NOT_YET: &str = "本机被控将在后续版本提供。";

    pub fn restart_if_outdated() -> Option<Result<String, String>> {
        None
    }

    pub fn state() -> (bool, bool, bool) {
        (false, false, false)
    }

    pub fn enable() -> Result<String, String> {
        Err(NOT_YET.into())
    }

    pub fn disable() -> Result<String, String> {
        Err(NOT_YET.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_message_lists_missing_permissions() {
        assert!(enabled_message(&[]).contains("已启动"));
        let text = enabled_message(&["录屏与系统录音", "辅助功能"]);
        assert!(text.contains("录屏与系统录音、辅助功能"), "{text}");
    }
}
