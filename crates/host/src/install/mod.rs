//! Keeps the host service running: a LaunchAgent in the user's session on
//! macOS; on Windows the system service for administrators, otherwise a
//! scheduled task that starts at logon in the user's desktop session.
//!
//! Both offer `install`, `uninstall`, `service_running`, `service_outdated`
//! and `Layout`. The task XML is rendered on every platform so it can be
//! tested anywhere.

#[cfg(target_os = "macos")]
mod macos;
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
    fn escapes_xml_special_characters() {
        assert_eq!(xml_escape(r#"a&b<c>"d'"#), "a&amp;b&lt;c&gt;&quot;d&apos;");
        assert_eq!(xml_escape("/Applications/中文 app"), "/Applications/中文 app");
    }
}
