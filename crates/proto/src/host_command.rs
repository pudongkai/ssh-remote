//! Commands a client has the remote sshd run to reach the services of the
//! host app, and what their failures mean.

/// First argument that switches `sshr` to the host side (`sshr host serve` ...).
pub const HOST_COMMAND: &str = "host";

/// Host subcommand that connects to the remote desktop service.
pub const DESKTOP_BRIDGE: &str = "bridge";

/// Host subcommand that connects to the terminal session service.
pub const TERM_BRIDGE: &str = "term-bridge";

/// Where the app is looked for on a remote Mac, in order.
const HOST_EXE_CANDIDATES: [&str; 2] = [
    "/Applications/SSHRemote.app/Contents/MacOS/sshr",
    "$HOME/Applications/SSHRemote.app/Contents/MacOS/sshr",
];

/// Exit status of `mac_command` when the host app is missing (the shell's
/// "command not found").
pub const HOST_MISSING_STATUS: i32 = 127;

/// cmd.exe's exit code for an unknown command.
const CMD_NOT_FOUND: i32 = 9009;

/// PowerShell's error id for an unknown command; unlike the message it is never translated.
const POWERSHELL_NOT_FOUND: &str = "CommandNotFoundException";

/// The command line that runs the subcommand `bridge` on a Mac. sshd hands
/// it to the login shell, which may be fish or zsh, so the script runs under
/// an explicit `/bin/sh`.
pub fn mac_command(bridge: &str) -> String {
    format!("/bin/sh -c {}", sh_single_quote(&bridge_script(bridge)))
}

/// Whether the outcome of `mac_command` shows that the remote shell is cmd
/// or PowerShell: cmd exits with 9009 for an unknown command, which a POSIX
/// ssh reports as its low byte (49), and PowerShell names
/// `CommandNotFoundException`. Error messages are not compared: Windows
/// translates them, and cmd's arrive in the console code page rather than UTF-8.
pub fn rejected_by_windows_shell(exit_code: Option<i32>, stderr: &[String]) -> bool {
    exit_code.is_some_and(|c| c == CMD_NOT_FOUND || c == CMD_NOT_FOUND & 0xFF)
        || stderr.iter().any(|line| line.contains(POWERSHELL_NOT_FOUND))
}

/// POSIX sh script that runs the subcommand `bridge` from the first installed host app, or
/// explains on stderr that the host app is missing. It contains no
/// backslashes or single quotes, so it survives quoting by any login shell.
fn bridge_script(bridge: &str) -> String {
    let candidates: Vec<String> = HOST_EXE_CANDIDATES.iter().map(|p| format!("\"{p}\"")).collect();
    format!(
        "for p in {}; do if [ -x \"$p\" ]; then exec \"$p\" {HOST_COMMAND} {bridge}; fi; done; \
         echo \"sshr: 被控端未安装 SSHRemote.app（/Applications 和 ~/Applications 下都没有找到），\
         请先在被控端把 SSHRemote.app 拖进“应用程序”，打开后在主界面点“启用被控”。\" >&2; exit {HOST_MISSING_STATUS}",
        candidates.join(" ")
    )
}

/// Quotes `s` as one shell word: `'...'`, with each `'` written as `'\''`.
fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_command_is_one_sh_word() {
        let script = bridge_script(DESKTOP_BRIDGE);
        assert!(!script.contains('\'') && !script.contains('\\'), "{script}");
        assert_eq!(mac_command(DESKTOP_BRIDGE), format!("/bin/sh -c '{script}'"));
        for candidate in HOST_EXE_CANDIDATES {
            assert!(script.contains(&format!("\"{candidate}\"")), "{script}");
        }
        assert!(script.contains("exec \"$p\" host bridge;"), "{script}");
        assert!(script.ends_with("exit 127"), "{script}");
    }

    /// A shell must read the quoted word back as exactly the original text.
    #[cfg(unix)]
    #[test]
    fn single_quoting_round_trips_through_sh() {
        for text in ["plain", "it's", "'", "a''b", "$HOME \"x\" `id` \\n"] {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("printf %s {}", sh_single_quote(text)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), text);
        }
    }

    /// With no host app at either location the script exits 127 with a message.
    #[cfg(unix)]
    #[test]
    fn script_reports_missing_host_app() {
        let home = tempfile::tempdir().unwrap();
        let script = bridge_script(DESKTOP_BRIDGE).replace(HOST_EXE_CANDIDATES[0], "/nonexistent/sshr");
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(&script).env("HOME", home.path()).output().unwrap();
        assert_eq!(out.status.code(), Some(HOST_MISSING_STATUS));
        assert!(String::from_utf8_lossy(&out.stderr).contains("被控端未安装 SSHRemote.app"));
    }
}
