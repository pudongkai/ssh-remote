//! Modal dialogs for the apps' Finder launch mode, shown through `osascript`.
//!
//! User-visible text is passed as `on run argv` arguments, never spliced into
//! the AppleScript source, so no quoting or escaping is needed and the text
//! cannot change the script.

use std::ffi::OsString;
use std::io;
use std::process::{Command, Output};

/// Dialog without an input box, with Cancel / OK buttons.
/// argv: title, message, cancel label, ok label.
const CONFIRM_SCRIPT: &str = r#"on run argv
	activate
	display dialog (item 2 of argv) with title (item 1 of argv) buttons {item 3 of argv, item 4 of argv} default button 2 cancel button 1
	return ""
end run"#;

/// Alert with a single OK button. argv: title, message, "critical" or "informational".
const ALERT_SCRIPT: &str = r#"on run argv
	activate
	if item 3 of argv is "critical" then
		display alert (item 1 of argv) message (item 2 of argv) as critical
	else
		display alert (item 1 of argv) message (item 2 of argv) as informational
	end if
end run"#;

/// AppleScript error number for "User canceled".
const USER_CANCELED: &str = "(-128)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertStyle {
    Informational,
    Critical,
}

/// Asks the user to confirm. Returns false if the user pressed Cancel.
pub fn confirm(title: &str, message: &str, ok: &str) -> io::Result<bool> {
    let output = run_script(CONFIRM_SCRIPT, &[title, message, "取消", ok])?;
    Ok(cancel_or(output)?.is_some())
}

/// Shows an alert and waits until it is dismissed.
pub fn alert(title: &str, message: &str, style: AlertStyle) -> io::Result<()> {
    let output = run_script(ALERT_SCRIPT, &alert_args(title, message, style))?;
    cancel_or(output).map(drop)
}

fn alert_args<'a>(title: &'a str, message: &'a str, style: AlertStyle) -> [&'a str; 3] {
    let style = match style {
        AlertStyle::Informational => "informational",
        AlertStyle::Critical => "critical",
    };
    [title, message, style]
}

/// `osascript -e <source> -- <args...>`; `--` keeps arguments that start with
/// `-` from being read as osascript options.
fn script_command(source: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new("osascript");
    cmd.arg("-e").arg(source).arg("--").args(args);
    cmd
}

fn run_script(source: &str, args: &[&str]) -> io::Result<Output> {
    script_command(source, args).output()
}

/// Stdout on success, `None` if the user canceled, an error otherwise.
fn cancel_or(output: Output) -> io::Result<Option<String>> {
    if output.status.success() {
        return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains(USER_CANCELED) {
        tracing::info!("dialog canceled by user");
        return Ok(None);
    }
    Err(io::Error::other(format!("osascript failed ({}): {}", output.status, stderr.trim())))
}

/// Command line arguments without the `-psn_<n>_<n>` process serial number
/// that older macOS versions add when an app is opened from Finder.
pub fn args_without_psn() -> Vec<OsString> {
    filter_psn(std::env::args_os())
}

fn filter_psn(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    args.into_iter().filter(|a| !a.to_string_lossy().starts_with("-psn_")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv_of(cmd: &Command) -> Vec<String> {
        cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn text_goes_into_argv_not_into_the_script() {
        let tricky = "\" & (do shell script \"id\") & \"";
        let cmd = script_command(ALERT_SCRIPT, &alert_args("t", tricky, AlertStyle::Critical));
        assert_eq!(cmd.get_program(), "osascript");
        assert_eq!(argv_of(&cmd), ["-e", ALERT_SCRIPT, "--", "t", tricky, "critical"]);
        for script in [CONFIRM_SCRIPT, ALERT_SCRIPT] {
            assert!(script.starts_with("on run argv"));
        }
    }

    #[test]
    fn psn_argument_is_dropped() {
        let args = ["/Applications/X.app/Contents/MacOS/x", "-psn_0_12345", "serve"].map(OsString::from);
        assert_eq!(filter_psn(args), ["/Applications/X.app/Contents/MacOS/x", "serve"].map(OsString::from));
    }

    /// Runs osascript with a script that only echoes argv, so no UI is shown.
    #[cfg(target_os = "macos")]
    #[test]
    fn argv_reaches_the_script_verbatim() {
        let echo = "on run argv\n\treturn (item 1 of argv) & \"|\" & (item 2 of argv)\nend run";
        let first = "-x \"quoted\" & end run";
        let second = "it's\\ 中文";
        let output = run_script(echo, &[first, second]).unwrap();
        let text = cancel_or(output).unwrap().unwrap();
        assert_eq!(text, format!("{first}|{second}\n"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn user_cancel_is_not_an_error() {
        let cancel = "on run argv\n\terror number -128\nend run";
        assert_eq!(cancel_or(run_script(cancel, &[]).unwrap()).unwrap(), None);
        let fail = "on run argv\n\terror \"boom\" number 1\nend run";
        assert!(cancel_or(run_script(fail, &[]).unwrap()).is_err());
    }
}
