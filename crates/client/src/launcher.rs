//! Finder launch mode (no arguments): the home window. Also the text checks
//! and messages it shares with the command line.

use std::process::ExitCode;

use sshr_proto::dialog::{self, AlertStyle};

use crate::Outcome;

pub fn run() -> ExitCode {
    sshr_proto::logging::init_stderr("info");
    tracing::info!("home mode");
    match crate::app::run_home() {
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
/// they usually name the cause (refused, timed out, permission denied).
pub fn failure_summary(target: &str, outcome: &Outcome) -> String {
    match outcome.stderr.iter().rev().find(|l| !l.trim().is_empty()) {
        Some(line) => format!("无法连接 {target}：{}", line.trim().trim_start_matches("ssh: ")),
        None => format!("无法连接 {target}：{}", outcome.reason),
    }
}

pub fn failure_message(target: &str, outcome: &Outcome) -> String {
    let mut text = format!("与 {target} 的连接失败：{}", outcome.reason);
    if !outcome.stderr.is_empty() {
        text.push_str("\n\nssh 输出的最后几行：\n");
        text.push_str(&outcome.stderr.join("\n"));
    }
    text.push_str(
        "\n\n请确认：能用密钥免密码登录（终端里 ssh 目标 不需要输入密码），\
         首次连接的主机已在终端里 ssh 一次并确认 host key，\
         被控端已安装 SSHRemote.app，并在它的主界面里启用过被控。",
    );
    text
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
        };
        assert_eq!(failure_summary("me@box", &outcome), "无法连接 me@box：Permission denied (publickey).");
        let refused = Outcome { stderr: vec!["ssh: connect to host box port 22: Connection refused".into(), "".into()], reason: outcome.reason.clone() };
        assert_eq!(failure_summary("box", &refused), "无法连接 box：connect to host box port 22: Connection refused");
        let text = failure_message("me@box", &outcome);
        assert!(text.contains("handshake failed: no sshr stream from remote"), "{text}");
        assert!(text.contains("Permission denied (publickey)."), "{text}");
    }
}
