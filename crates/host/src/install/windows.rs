//! Windows: for an administrator, the system service `SSHRemoteHost`
//! (`system_service`) runs a copy of `sshr.exe` from Program Files as
//! LocalSystem, which also reaches the lock screen and UAC prompts; setting
//! it up takes one UAC prompt (`elevate`). For a standard user, a scheduled
//! task, registered with `schtasks.exe /XML`, runs `SSHRemote.exe host serve`
//! at the user's logon in their desktop session and needs no administrator
//! rights. The task XML, command lines and version comparison are plain Rust
//! and build on every platform; the control in `service` only builds on Windows.

#[cfg(windows)]
mod elevate;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod system_service;

use std::path::{Path, PathBuf};

use sshr_proto::paths::{WINDOWS_CONSOLE_EXE as CONSOLE_EXE, WINDOWS_GUI_EXE as GUI_EXE};

use super::xml_escape;

#[cfg(windows)]
pub use service::{account_is_admin, install, service_outdated, service_running, task_registered, uninstall, Layout};
#[cfg(windows)]
pub use system_service::{installed_exe, installed_version, state as system_service_state};

/// Exit status of `host install` when the system service is installed and
/// this account, not an administrator, cannot update it; the installer
/// tells the user to run it from an administrator account.
pub const NEEDS_ADMIN_EXIT: u8 = 3;

/// `host install` was refused: only an administrator can update the
/// installed system service. Exits with `NEEDS_ADMIN_EXIT`.
#[derive(Debug)]
pub struct SystemServiceNeedsAdmin;

impl std::fmt::Display for SystemServiceNeedsAdmin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("本机已安装 SSHRemote 系统服务，只有管理员账户能更新它；被控端也只允许管理员账户连接。")
    }
}

impl std::error::Error for SystemServiceNeedsAdmin {}

/// Windows errors of a file another process still has open:
/// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION` and `ERROR_LOCK_VIOLATION`.
const IN_USE_ERRORS: [i32; 3] = [5, 32, 33];

/// Whether `e` means the file is still in use and a retry may succeed.
#[cfg_attr(not(windows), allow(dead_code))]
fn file_in_use(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error().is_some_and(|code| IN_USE_ERRORS.contains(&code))
}

/// How `sshr.exe`, the copy the system service runs, reaches the host commands.
const CONSOLE_HOST_PREFIX: &str = "host";

/// Arguments after the executable on the system service's command line.
#[cfg_attr(not(windows), allow(dead_code))]
fn system_service_args() -> [&'static str; 2] {
    [CONSOLE_HOST_PREFIX, "service"]
}

/// Arguments that make the installed copy print its version.
#[cfg_attr(not(windows), allow(dead_code))]
fn version_args() -> [&'static str; 2] {
    [CONSOLE_HOST_PREFIX, "--version"]
}

/// The version in the output of `--version` (`sshr-host 0.3.0`): its last
/// word, when that starts with a digit.
#[cfg_attr(not(windows), allow(dead_code))]
fn version_in_output(text: &str) -> Option<&str> {
    text.split_whitespace().last().filter(|word| word.starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether version `ours` is strictly newer than `installed`. Dot-separated
/// parts are compared as numbers from the left, a missing part counts as 0,
/// and anything after a part's leading digits (`-beta`) is ignored.
#[cfg_attr(not(windows), allow(dead_code))]
fn version_newer(ours: &str, installed: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> {
        v.split('.')
            .map(|part| {
                let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().unwrap_or(0)
            })
            .collect()
    };
    let (a, b) = (parts(ours), parts(installed));
    let len = a.len().max(b.len());
    let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
    (0..len).map(|i| at(&a, i).cmp(&at(&b, i))).find(|o| o.is_ne()) == Some(std::cmp::Ordering::Greater)
}

/// The task lives in the root folder, where a standard user may create
/// tasks; the user name keeps tasks of several users on one machine apart.
pub fn task_name(user: &str) -> String {
    format!("SSHRemote Host ({user})")
}

/// Task definition that starts `exe args...` at `user_sid`'s logon with that
/// user's highest rights (elevated for an administrator, normal otherwise:
/// Windows drops input sent to an elevated window from a non-elevated
/// process), never stops it for running long, and restarts it
/// after a failure.
pub fn render_task_xml(exe: &Path, args: &[&str], user_sid: &str) -> String {
    let command = xml_escape(&exe.to_string_lossy());
    let arguments = xml_escape(&command_line(args));
    let sid = xml_escape(user_sid);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>SSHRemote host service: lets other computers view and control this desktop over SSH.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{sid}</UserId>
    </LogonTrigger>
    <!-- Brings the service back after it crashed or was ended: a run while
         it is still running is ignored (MultipleInstancesPolicy). -->
    <TimeTrigger>
      <Enabled>true</Enabled>
      <StartBoundary>2000-01-01T00:00:00</StartBoundary>
      <Repetition>
        <Interval>PT5M</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <!-- The default limit of 72 hours would stop the service. -->
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <!-- The default 7 runs below normal priority and slows down encoding. -->
    <Priority>4</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// Joins `args` into one command line that the MSVC runtime splits back
/// into the same arguments.
fn command_line(args: &[&str]) -> String {
    args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ")
}

fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            // The backslashes already written are doubled, then the quote is escaped.
            '"' => {
                out.push_str(&"\\".repeat(backslashes + 1));
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        out.push(c);
    }
    // Backslashes before the closing quote must not escape it.
    out.push_str(&"\\".repeat(backslashes));
    out.push('"');
    out
}

/// The executable the task should run. `sshr.exe` is a console program, so
/// the GUI build next to it is preferred; without one, `current` is used.
#[cfg_attr(not(windows), allow(dead_code))]
fn service_exe(current: &Path, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let is_console = current.file_name().is_some_and(|n| n.eq_ignore_ascii_case(CONSOLE_EXE));
    if is_console {
        if let Some(gui) = current.parent().map(|dir| dir.join(GUI_EXE)).filter(|p| exists(p)) {
            return gui;
        }
    }
    current.to_path_buf()
}

/// Whether `exe` runs from a place that goes away, such as a zip file that
/// Explorer extracted to the temporary folder.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_transient_location(exe: &Path, temp_dir: &Path) -> bool {
    let normalize = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let (exe, temp) = (normalize(exe), normalize(temp_dir));
    !temp.is_empty() && exe.starts_with(&format!("{temp}\\"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_arguments_like_the_msvc_runtime_expects() {
        assert_eq!(command_line(&["host", "serve"]), "host serve");
        assert_eq!(quote_arg(""), r#""""#);
        assert_eq!(quote_arg("a b"), r#""a b""#);
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_arg(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote_arg(r"C:\no\quotes"), r"C:\no\quotes");
        assert_eq!(quote_arg(r#"a\"b c"#), r#""a\\\"b c""#);
    }

    #[test]
    fn prefers_the_gui_executable_next_to_sshr_exe() {
        let console = Path::new("C:/Programs/SSHRemote/sshr.exe");
        let gui = Path::new("C:/Programs/SSHRemote").join(GUI_EXE);
        assert_eq!(service_exe(console, |p| p == gui), gui);
        assert_eq!(service_exe(console, |_| false), console);
        let upper = Path::new("C:/Programs/SSHRemote/SSHR.EXE");
        assert_eq!(service_exe(upper, |p| p == Path::new("C:/Programs/SSHRemote").join(GUI_EXE)), gui);
        let host = Path::new("C:/Programs/SSHRemote/sshr-host.exe");
        assert_eq!(service_exe(host, |_| true), host);
    }

    #[test]
    fn system_service_runs_the_host_commands_of_sshr_exe() {
        assert_eq!(system_service_args(), ["host", "service"]);
        assert_eq!(version_args(), ["host", "--version"]);
    }

    #[test]
    fn reads_the_version_from_version_output() {
        assert_eq!(version_in_output("sshr-host 0.3.0\n"), Some("0.3.0"));
        assert_eq!(version_in_output("sshr host 1.2.10-beta"), Some("1.2.10-beta"));
        assert_eq!(version_in_output(""), None);
        assert_eq!(version_in_output("error: unexpected argument"), None);
    }

    #[test]
    fn only_a_strictly_newer_version_is_newer() {
        assert!(version_newer("0.3.1", "0.3.0"));
        assert!(version_newer("0.10.0", "0.9.9"));
        assert!(version_newer("1.0", "0.99.99"));
        assert!(version_newer("0.3.0.1", "0.3.0"));
        assert!(!version_newer("0.3.0", "0.3.0"));
        assert!(!version_newer("0.3", "0.3.0"));
        assert!(!version_newer("0.3.0", "0.4.0"));
        assert!(!version_newer("0.3.0-beta", "0.3.0"));
        assert!(version_newer("0.3.1-beta", "0.3.0"));
    }

    #[test]
    fn files_still_open_elsewhere_are_retried() {
        use std::io::{Error, ErrorKind};
        assert!(file_in_use(&Error::from_raw_os_error(32)));
        assert!(file_in_use(&Error::from_raw_os_error(33)));
        assert!(file_in_use(&Error::from(ErrorKind::PermissionDenied)));
        assert!(!file_in_use(&Error::from(ErrorKind::NotFound)));
        assert!(!file_in_use(&Error::from_raw_os_error(112)));
    }

    #[test]
    fn temporary_folder_is_transient() {
        let temp = Path::new(r"C:\Users\me\AppData\Local\Temp\");
        assert!(is_transient_location(Path::new(r"C:\Users\me\AppData\Local\Temp\Temp1_sshr.zip\sshr.exe"), temp));
        assert!(is_transient_location(Path::new(r"c:\users\ME\appdata\local\temp\x\sshr.exe"), temp));
        assert!(!is_transient_location(Path::new(r"C:\Users\me\AppData\Local\Programs\SSHRemote\sshr.exe"), temp));
        assert!(!is_transient_location(Path::new(r"C:\Users\me\AppData\Local\Temporary\sshr.exe"), temp));
    }
}
