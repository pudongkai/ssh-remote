//! Finder launch mode (no subcommand): install and start the service, ask for
//! the TCC permissions it needs and report the result in a dialog.

use sshr_proto::dialog::{self, AlertStyle};

use crate::install;
use crate::macos::permissions;

const TITLE: &str = "SSH Remote";

/// `service_prefix` is passed on to `install::install`.
pub fn run(service_prefix: &[&str]) {
    tracing::info!("launcher mode");
    let message = match install::install(service_prefix) {
        Ok(pid) => {
            tracing::info!(pid, "launcher: service installed");
            permission_message(request_missing_permissions())
        }
        Err(e) => {
            tracing::error!(error = format!("{e:#}"), "launcher: install failed");
            (AlertStyle::Critical, format!("安装后台服务失败：\n\n{e:#}"))
        }
    };
    if let Err(e) = dialog::alert(TITLE, &message.1, message.0) {
        tracing::error!(error = %e, "cannot show dialog");
    }
}

/// Missing permission names, in the order they appear in System Settings.
fn request_missing_permissions() -> Vec<&'static str> {
    let mut missing = Vec::new();
    if !permissions::screen_capture_granted() {
        tracing::info!("launcher: requesting screen recording permission");
        if !permissions::request_screen_capture() {
            missing.push("录屏与系统录音");
        }
    }
    if !permissions::accessibility_trusted() {
        tracing::info!("launcher: requesting accessibility permission");
        if !permissions::request_accessibility() {
            missing.push("辅助功能");
        }
    }
    tracing::info!(?missing, "launcher: permission check done");
    missing
}

fn permission_message(missing: Vec<&str>) -> (AlertStyle, String) {
    if missing.is_empty() {
        return (AlertStyle::Informational, "服务已启动，可以从控制端连接本机。".into());
    }
    let text = format!(
        "服务已启动，但还缺少权限，控制端会看不到画面或无法操作。\n\n\
         请在 系统设置 → 隐私与安全性 → {} 中打开 SSHRemote，然后再次打开本应用，在主界面点“启用被控”。",
        missing.join(" / ")
    );
    (AlertStyle::Critical, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_lists_missing_permissions() {
        assert_eq!(permission_message(vec![]).0, AlertStyle::Informational);
        let (style, text) = permission_message(vec!["录屏与系统录音", "辅助功能"]);
        assert_eq!(style, AlertStyle::Critical);
        assert!(text.contains("录屏与系统录音 / 辅助功能 中打开 SSHRemote"), "{text}");
    }
}
