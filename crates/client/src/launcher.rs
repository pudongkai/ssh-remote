//! Launch without arguments (Finder, Start menu): the home window. Also the
//! text checks and messages it shares with the command line.

use std::process::ExitCode;

use sshr_proto::dialog::{self, AlertStyle};

use crate::cli::{RemoteOs, WINDOWS_INSTALL_DIR};
use crate::single_instance::{self, Instance};
use crate::Outcome;

pub fn run() -> ExitCode {
    sshr_proto::logging::init_stderr("info");
    tracing::info!("home mode");
    let Instance::Primary(instance) = single_instance::acquire() else {
        return ExitCode::SUCCESS;
    };
    match crate::app::run_home(instance) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = format!("{e:#}"), "home window failed");
            // Without a window there is nowhere else to tell the user.
            if let Err(e) = dialog::alert("SSH Remote", &format!("无法打开主界面：\n\n{e:#}"), AlertStyle::Critical) {
                tracing::error!(error = %e, "cannot show dialog");
            }
            ExitCode::FAILURE
        }
    }
}

/// Trims the input and rejects what ssh would read as options or several words.
pub fn validate_target(input: &str) -> Result<String, &'static str> {
    let target = input.trim();
    if target.is_empty() {
        return Err("没有输入目标。");
    }
    if target.starts_with('-') {
        return Err("目标不能以 - 开头。");
    }
    if target.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("目标不能包含空格。");
    }
    Ok(target.to_string())
}

/// One line for the home window: ssh's last words when there are any, since
/// they usually name the cause (refused, timed out, permission denied). A
/// Windows host without the app gets the install location instead of the
/// shell's message, which may not even be readable (console code page).
pub fn failure_summary(target: &str, outcome: &Outcome, os: RemoteOs) -> String {
    if os == RemoteOs::Windows && outcome.windows_command_missing() {
        return format!("无法连接 {target}：{}", windows_missing_text());
    }
    match outcome.stderr.iter().rev().find(|l| !l.trim().is_empty()) {
        Some(line) => format!("无法连接 {target}：{}", line.trim().trim_start_matches("ssh: ")),
        None => format!("无法连接 {target}：{}", outcome.reason),
    }
}

pub fn failure_message(target: &str, outcome: &Outcome, os: RemoteOs) -> String {
    let mut text = format!("与 {target} 的连接失败：{}", outcome.reason);
    if !outcome.stderr.is_empty() {
        text.push_str("\n\nssh 输出的最后几行：\n");
        text.push_str(&outcome.stderr.join("\n"));
    }
    let hint = match os {
        RemoteOs::Windows => format!(
            "被控端安装并启动了 OpenSSH 服务器（sshd），已把 SSHRemote 安装在 {WINDOWS_INSTALL_DIR}，并在它的主界面里启用过被控。"
        ),
        RemoteOs::Macos | RemoteOs::Auto => "被控端开启了远程登录（SSH），已安装 SSHRemote.app，并在它的主界面里启用过被控。".into(),
    };
    text.push_str(&format!("\n\n请确认：目标地址正确、网络能连通，{hint}"));
    text
}

fn windows_missing_text() -> String {
    format!("被控端未安装 SSHRemote（应安装在 {WINDOWS_INSTALL_DIR}）。")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::EndReason;

    #[test]
    fn validates_targets() {
        assert_eq!(validate_target("  me@box \n"), Ok("me@box".to_string()));
        assert!(validate_target("").is_err());
        assert!(validate_target("-oProxyCommand=x").is_err());
        assert!(validate_target("me@box ls").is_err());
    }

    #[test]
    fn failure_message_includes_reason_and_stderr() {
        let outcome = Outcome {
            reason: EndReason::HandshakeFailed("no sshr stream from remote".into()),
            stderr: vec!["Permission denied (publickey).".into()],
            exit_code: Some(255),
        };
        assert_eq!(failure_summary("me@box", &outcome, RemoteOs::Auto), "无法连接 me@box：Permission denied (publickey).");
        let refused = Outcome {
            stderr: vec!["ssh: connect to host box port 22: Connection refused".into(), "".into()],
            reason: outcome.reason.clone(),
            exit_code: Some(255),
        };
        assert_eq!(failure_summary("box", &refused, RemoteOs::Windows), "无法连接 box：connect to host box port 22: Connection refused");
        let text = failure_message("me@box", &outcome, RemoteOs::Macos);
        assert!(text.contains("handshake failed: no sshr stream from remote"), "{text}");
        assert!(text.contains("Permission denied (publickey)."), "{text}");
        assert!(text.contains("SSHRemote.app"), "{text}");
    }

    #[test]
    fn windows_host_without_the_app_names_the_install_location() {
        let outcome = Outcome {
            reason: EndReason::HandshakeFailed("no sshr stream from remote".into()),
            stderr: vec!["'.' \u{fffd}\u{fffd}".into()],
            exit_code: Some(9009),
        };
        let summary = failure_summary("pc", &outcome, RemoteOs::Windows);
        assert_eq!(summary, r"无法连接 pc：被控端未安装 SSHRemote（应安装在 %LOCALAPPDATA%\Programs\SSHRemote）。");
        assert!(failure_message("pc", &outcome, RemoteOs::Windows).contains(r"%LOCALAPPDATA%\Programs\SSHRemote"));
        // Before the system is known the same exit code only triggers the retry, not this text.
        assert!(!failure_summary("pc", &outcome, RemoteOs::Auto).contains("未安装"));
    }
}
