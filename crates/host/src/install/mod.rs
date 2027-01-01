//! Keeps the host service running: a LaunchAgent in the user's session on
//! macOS; on Windows the system service for administrators, otherwise a
//! scheduled task that starts at logon in the user's desktop session.
//!
//! Both offer `install`, `uninstall`, `service_running`, `service_outdated`,
//! `running_sessions` and `Layout`. The task XML is rendered on every platform so it can be
//! tested anywhere.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub mod sessiond;
mod windows;

use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use anyhow::{Context, Result};

#[cfg(target_os = "macos")]
pub use macos::*;
pub use windows::{render_task_xml, task_name, SystemServiceNeedsAdmin, NEEDS_ADMIN_EXIT};
#[cfg(windows)]
pub use windows::{
    account_is_admin, install, installed_exe, installed_version, service_outdated, service_running,
    system_service_state, task_registered, uninstall, Layout,
};

/// Terminal sessions running on this computer and what `install` does to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunningSessions {
    /// `None` if it could not be found out.
    pub count: Option<usize>,
    /// Whether `install` would restart the session service, which ends them.
    pub end_on_install: bool,
}

impl RunningSessions {
    /// What to tell the user before `install`; `None` if no session is running.
    pub fn notice(&self) -> Option<String> {
        let effect = match (self.count, self.end_on_install) {
            (Some(0), _) => return None,
            (Some(_), true) => "更新会结束它们，其中的 Claude 对话之后可以恢复。",
            (None, true) => "如果有，更新会结束它们，其中的 Claude 对话之后可以恢复。",
            (_, false) => "这次只重启远程桌面服务，不会结束终端会话，但正在进行的远程桌面连接会断开。",
        };
        Some(self.describe(effect))
    }

    /// What to tell the user before `uninstall`, which always ends the
    /// sessions; `None` if no session is running.
    pub fn stop_notice(&self) -> Option<String> {
        let effect = match self.count {
            Some(0) => return None,
            Some(_) => "停止被控会结束它们，其中的 Claude 对话在重新启用被控后可以恢复。",
            None => "如果有，停止被控会结束它们，其中的 Claude 对话在重新启用被控后可以恢复。",
        };
        Some(self.describe(effect))
    }

    fn describe(&self, effect: &str) -> String {
        match self.count {
            Some(count) => format!("有 {count} 个终端会话正在运行。{effect}"),
            None => format!("查不到有没有终端会话正在运行。{effect}"),
        }
    }
}

/// Terminal sessions only run on macOS.
#[cfg(not(target_os = "macos"))]
pub fn running_sessions() -> RunningSessions {
    RunningSessions { count: Some(0), end_on_install: false }
}

/// How long to wait for the local sshd to answer.
const SSHD_PROBE: Duration = Duration::from_millis(300);

/// Whether sshd accepts connections on 127.0.0.1:22, i.e. Remote Login (macOS)
/// or OpenSSH Server (Windows) is on.
pub fn sshd_listening() -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], 22)), SSHD_PROBE).is_ok()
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

/// stdout and stderr of a finished helper process, trimmed, for logs and errors.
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
    fn notice_tells_the_count_and_never_takes_unknown_for_none() {
        let notice = |count, end_on_install| RunningSessions { count, end_on_install }.notice();
        assert_eq!(notice(Some(0), true), None);
        let ending = notice(Some(3), true).unwrap();
        assert!(ending.contains("有 3 个终端会话正在运行") && ending.contains("更新会结束它们"), "{ending}");
        let kept = notice(Some(1), false).unwrap();
        assert!(kept.contains("有 1 个") && kept.contains("不会结束终端会话"), "{kept}");
        for end_on_install in [true, false] {
            assert!(notice(None, end_on_install).unwrap().contains("查不到"));
        }
    }

    #[test]
    fn stop_notice_says_that_sessions_end() {
        // Stopping ends the sessions whatever an update would do.
        for end_on_install in [true, false] {
            let notice = |count| RunningSessions { count, end_on_install }.stop_notice();
            assert_eq!(notice(Some(0)), None);
            let known = notice(Some(2)).unwrap();
            assert!(known.contains("有 2 个终端会话正在运行") && known.contains("停止被控会结束它们"), "{known}");
            let unknown = notice(None).unwrap();
            assert!(unknown.contains("查不到") && unknown.contains("停止被控会结束它们"), "{unknown}");
        }
    }

    #[test]
    fn escapes_xml_special_characters() {
        assert_eq!(xml_escape(r#"a&b<c>"d'"#), "a&amp;b&lt;c&gt;&quot;d&apos;");
        assert_eq!(xml_escape("/Applications/中文 app"), "/Applications/中文 app");
    }
}
