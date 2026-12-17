//! Command line options and the transport command they produce.

use std::path::{Path, PathBuf};

use clap::{Parser, ValueEnum};
use sshr_proto::{Os, Quality};

use crate::remote::TransportCommand;
use crate::session::EndReason;

/// First argument that switches `sshr` to the host side (`sshr host serve` ...).
pub const HOST_COMMAND: &str = "host";

/// Where the app is looked for on a remote Mac, in order.
const HOST_EXE_CANDIDATES: [&str; 2] = [
    "/Applications/SSHRemote.app/Contents/MacOS/sshr",
    "$HOME/Applications/SSHRemote.app/Contents/MacOS/sshr",
];

/// Exit status of the default remote command when the host app is missing
/// (the shell's "command not found").
const HOST_MISSING_STATUS: u8 = 127;

/// The host executable on a remote Windows machine, relative to the user's
/// home directory, where Win32-OpenSSH runs remote commands. Without spaces
/// or variables, cmd and PowerShell both run it as written.
const WINDOWS_HOST_EXE: &str = r".\AppData\Local\Programs\SSHRemote\sshr.exe";

/// Install location on Windows, as told to the user.
pub const WINDOWS_INSTALL_DIR: &str = r"%LOCALAPPDATA%\Programs\SSHRemote";

/// Exit status of ssh itself when it could not connect or log in.
const SSH_ERROR_STATUS: i32 = 255;

/// cmd.exe's exit code for an unknown command.
const CMD_NOT_FOUND: i32 = 9009;

/// PowerShell's error id for an unknown command; unlike the message it is never translated.
const POWERSHELL_NOT_FOUND: &str = "CommandNotFoundException";

/// System of the remote machine, which decides the remote command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RemoteOs {
    /// The remembered system; for a new host macOS first, then Windows when
    /// the remote shell cannot find the macOS command.
    Auto,
    Macos,
    Windows,
}

impl RemoteOs {
    /// The system a host reported in its handshake, when it is one we can start.
    pub fn from_host(os: Os) -> Option<RemoteOs> {
        match os {
            Os::MacOs => Some(RemoteOs::Macos),
            Os::Windows => Some(RemoteOs::Windows),
            Os::Other => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RemoteOs::Auto => "auto",
            RemoteOs::Macos => "macos",
            RemoteOs::Windows => "windows",
        }
    }

    pub fn parse(s: &str) -> Option<RemoteOs> {
        RemoteOs::from_str(s, true).ok()
    }
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "sshr",
    version,
    about = "Remote desktop for macOS and Windows over ssh",
    after_help = "Host side (the computer being controlled): sshr host --help"
)]
pub struct Args {
    /// ssh destination, e.g. user@host or a Host alias from ~/.ssh/config.
    #[arg(required_unless_present = "command")]
    pub target: Option<String>,

    /// Index of the remote display to show.
    #[arg(long, default_value_t = 0)]
    pub display: u32,

    /// Video quality: standard (up to 1920 px wide), high (up to 2560) or
    /// original (native resolution). The home window (and on macOS the 设置
    /// menu) changes it while connected.
    #[arg(long, default_value = "high", value_parser = parse_quality)]
    pub quality: Quality,

    /// Frame rate (the host allows at most 60).
    #[arg(long, default_value_t = 30)]
    pub fps: u32,

    /// System of the remote machine. auto uses the one remembered from an
    /// earlier connection, else tries macOS and then Windows.
    #[arg(long, value_enum, default_value_t = RemoteOs::Auto)]
    pub remote_os: RemoteOs,

    /// Remote command, run with `bridge` appended, e.g. "~/bin/sshr host" or
    /// a standalone sshr-host [default: `sshr host` from SSHRemote.app in
    /// /Applications, then ~/Applications; on Windows
    /// .\AppData\Local\Programs\SSHRemote\sshr.exe host].
    #[arg(long)]
    pub remote_cmd: Option<String>,

    /// ssh executable [default: ssh; on Windows the system's
    /// %SystemRoot%\System32\OpenSSH\ssh.exe, else ssh.exe from PATH].
    #[arg(long, value_name = "PATH")]
    pub ssh_program: Option<String>,

    /// Extra ssh option, passed as `-o <opt>`. Repeatable.
    #[arg(long = "ssh-option", value_name = "OPT")]
    pub ssh_options: Vec<String>,

    /// Run this shell command (sh, or cmd on Windows) instead of ssh; its
    /// stdio carries the protocol.
    #[arg(long)]
    pub command: Option<String>,

    /// No window: decode `--frames` frames, then exit.
    #[arg(long, requires = "frames")]
    pub headless: bool,

    /// Number of frames to decode in headless mode.
    #[arg(long, requires = "headless")]
    pub frames: Option<u64>,
}

impl Args {
    /// Connection to `target` over ssh with otherwise default options.
    pub fn for_target(target: &str, quality: Quality, fps: u32, remote_os: RemoteOs) -> Args {
        Args {
            target: Some(target.to_string()),
            display: 0,
            quality,
            fps,
            remote_os,
            remote_cmd: None,
            ssh_program: None,
            ssh_options: Vec::new(),
            command: None,
            headless: false,
            frames: None,
        }
    }

    /// The process that carries the protocol on its stdio.
    /// `batch_mode` makes ssh fail instead of prompting for a password or host
    /// key, for when there is no terminal to answer on.
    pub fn transport_command(&self, batch_mode: bool) -> TransportCommand {
        if let Some(cmd) = &self.command {
            return local_shell_command(cmd, Os::current());
        }
        let mut args: Vec<String> = vec!["-T".into(), "-o".into(), "Compression=no".into()];
        if batch_mode {
            args.extend(["-o".into(), "BatchMode=yes".into()]);
        }
        for opt in &self.ssh_options {
            args.push("-o".into());
            args.push(opt.clone());
        }
        args.push(self.target.clone().unwrap_or_default());
        match &self.remote_cmd {
            Some(cmd) => args.extend([cmd.clone(), "bridge".into()]),
            None => args.push(remote_command(self.remote_os)),
        }
        TransportCommand::new(self.ssh_program(), args)
    }

    /// Whether the remote system is still to be found out by trying: the
    /// default remote command over ssh, with no system known.
    pub fn detects_remote_os(&self) -> bool {
        self.remote_os == RemoteOs::Auto && self.remote_cmd.is_none() && self.command.is_none() && self.target.is_some()
    }

    fn ssh_program(&self) -> String {
        match &self.ssh_program {
            Some(program) => program.clone(),
            None if cfg!(windows) => windows_ssh_program(&windows_ssh_candidates(), Path::is_file),
            None => "ssh".into(),
        }
    }

    /// Short name of the remote end for the window title and logs.
    pub fn label(&self) -> String {
        match (&self.target, &self.command) {
            (Some(t), _) => t.clone(),
            (None, Some(c)) => c.clone(),
            (None, None) => String::new(),
        }
    }
}

/// Command line name of each quality.
pub fn quality_name(quality: Quality) -> &'static str {
    match quality {
        Quality::Standard => "standard",
        Quality::High => "high",
        Quality::Original => "original",
    }
}

pub fn parse_quality(s: &str) -> Result<Quality, String> {
    Quality::ALL.into_iter().find(|q| quality_name(*q) == s).ok_or_else(|| {
        let names: Vec<&str> = Quality::ALL.into_iter().map(quality_name).collect();
        format!("expected one of: {}", names.join(", "))
    })
}

/// The remote command line for ssh when no `--remote-cmd` is given.
/// macOS (and an unknown system) gets a script that ssh hands to the remote
/// login shell, which may be fish or zsh, so it runs under an explicit
/// `/bin/sh`.
pub fn remote_command(os: RemoteOs) -> String {
    match os {
        RemoteOs::Windows => format!("{WINDOWS_HOST_EXE} {HOST_COMMAND} bridge"),
        RemoteOs::Auto | RemoteOs::Macos => format!("/bin/sh -c {}", sh_single_quote(&host_bridge_script())),
    }
}

/// Whether a first try with the macOS command failed because the remote
/// shell is cmd or PowerShell: cmd exits with 9009 for an unknown command,
/// which a POSIX ssh reports as its low byte (49), and PowerShell names
/// `CommandNotFoundException`. Some Win32-OpenSSH builds report every cmd
/// failure as 1, and cmd reads `/bin/sh` as a missing path, so a remote that
/// wrote nothing and exited with any other failure than the script's own
/// `HOST_MISSING_STATUS` or ssh's `SSH_ERROR_STATUS` counts too: a POSIX
/// shell runs the script, which either starts the host or exits with
/// `HOST_MISSING_STATUS`.
/// Error messages are not compared: Windows translates them, and cmd's
/// arrive in the console code page rather than UTF-8.
pub fn windows_command_not_found(reason: &EndReason, exit_code: Option<i32>, stderr: &[String]) -> bool {
    let silent = match reason {
        EndReason::NoOutput => true,
        EndReason::HandshakeFailed(_) => false,
        _ => return false,
    };
    let code_matches = exit_code.is_some_and(|c| c == CMD_NOT_FOUND || c == CMD_NOT_FOUND & 0xFF);
    let silent_failure = silent
        && exit_code.is_some_and(|c| c != 0 && c != i32::from(HOST_MISSING_STATUS) && c != SSH_ERROR_STATUS);
    code_matches || silent_failure || stderr.iter().any(|line| line.contains(POWERSHELL_NOT_FOUND))
}

/// `--command` runs under the local shell: `sh -c`, or on Windows `cmd /S /C "<command>"`,
/// where `/S` makes cmd strip exactly the added outer quotes.
fn local_shell_command(cmd: &str, os: Os) -> TransportCommand {
    match os {
        Os::Windows => TransportCommand { raw_arg: Some(format!("/S /C \"{cmd}\"")), ..TransportCommand::new("cmd", Vec::new()) },
        _ => TransportCommand::new("sh", vec!["-c".into(), cmd.into()]),
    }
}

/// Microsoft's OpenSSH clients, newest first: the separately installed one
/// (`winget install Microsoft.OpenSSH.Preview`), then the system's own.
fn windows_ssh_candidates() -> Vec<PathBuf> {
    let program_files = std::env::var_os("ProgramFiles").map(|dir| Path::new(&dir).join("OpenSSH").join("ssh.exe"));
    let system = std::env::var_os("SystemRoot").map(|root| Path::new(&root).join("System32").join("OpenSSH").join("ssh.exe"));
    program_files.into_iter().chain(system).collect()
}

/// The first of `candidates` that exists, else `ssh.exe` from PATH. Other
/// copies earlier in PATH (such as Git for Windows') use different
/// configuration locations, so Microsoft's builds come first.
fn windows_ssh_program(candidates: &[PathBuf], exists: impl Fn(&Path) -> bool) -> String {
    match candidates.iter().find(|path| exists(path)) {
        Some(path) => path.to_string_lossy().into_owned(),
        None => "ssh.exe".into(),
    }
}

/// POSIX sh script that runs `bridge` from the first installed host app, or
/// explains on stderr that the host app is missing. It contains no
/// backslashes or single quotes, so it survives quoting by any login shell.
pub fn host_bridge_script() -> String {
    let candidates: Vec<String> = HOST_EXE_CANDIDATES.iter().map(|p| format!("\"{p}\"")).collect();
    format!(
        "for p in {}; do if [ -x \"$p\" ]; then exec \"$p\" {HOST_COMMAND} bridge; fi; done; \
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

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("sshr").chain(args.iter().copied()))
    }

    #[test]
    fn default_ssh_command() {
        let a = parse(&["me@box", "--ssh-option", "Port=2222", "--ssh-option", "User=x"]).unwrap();
        let command = a.transport_command(false);
        assert_eq!(command.program, if cfg!(windows) { "ssh.exe" } else { "ssh" });
        let remote = remote_command(RemoteOs::Auto);
        assert_eq!(command.args, ["-T", "-o", "Compression=no", "-o", "Port=2222", "-o", "User=x", "me@box", remote.as_str()]);
        assert_eq!((a.display, a.quality, a.fps, a.remote_os), (0, Quality::High, 30, RemoteOs::Auto));
        assert!(a.detects_remote_os());
    }

    #[test]
    fn quality_option() {
        assert_eq!(parse(&["box", "--quality", "original"]).unwrap().quality, Quality::Original);
        assert_eq!(parse(&["box", "--quality", "standard"]).unwrap().quality, Quality::Standard);
        assert!(parse(&["box", "--quality", "ultra"]).is_err());
    }

    #[test]
    fn batch_mode_and_explicit_remote_cmd() {
        let a = parse(&["me@box", "--remote-cmd", "~/bin/sshr-host"]).unwrap();
        let args = a.transport_command(true).args;
        assert_eq!(args, ["-T", "-o", "Compression=no", "-o", "BatchMode=yes", "me@box", "~/bin/sshr-host", "bridge"]);
        assert!(!a.detects_remote_os());
    }

    #[test]
    fn remote_os_and_ssh_program_options() {
        let a = parse(&["box", "--remote-os", "windows", "--ssh-program", "/opt/ssh"]).unwrap();
        let command = a.transport_command(false);
        assert_eq!(command.program, "/opt/ssh");
        assert_eq!(command.args.last().unwrap(), r".\AppData\Local\Programs\SSHRemote\sshr.exe host bridge");
        assert!(!a.detects_remote_os());
        assert_eq!(parse(&["box", "--remote-os", "macos"]).unwrap().remote_os, RemoteOs::Macos);
        assert!(parse(&["box", "--remote-os", "linux"]).is_err());
        assert_eq!(RemoteOs::parse("Windows"), Some(RemoteOs::Windows));
        assert_eq!(RemoteOs::parse(RemoteOs::Macos.name()), Some(RemoteOs::Macos));
    }

    /// The macOS command is byte for byte the one earlier versions sent.
    #[test]
    fn mac_remote_command_is_unchanged() {
        let expected = "/bin/sh -c 'for p in \"/Applications/SSHRemote.app/Contents/MacOS/sshr\" \
             \"$HOME/Applications/SSHRemote.app/Contents/MacOS/sshr\"; do if [ -x \"$p\" ]; then exec \"$p\" host bridge; fi; done; \
             echo \"sshr: 被控端未安装 SSHRemote.app（/Applications 和 ~/Applications 下都没有找到），\
             请先在被控端把 SSHRemote.app 拖进“应用程序”，打开后在主界面点“启用被控”。\" >&2; exit 127'";
        assert_eq!(remote_command(RemoteOs::Macos), expected);
        assert_eq!(remote_command(RemoteOs::Auto), expected);
    }

    #[test]
    fn detects_windows_shells_without_false_alarms() {
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let failed = EndReason::HandshakeFailed("no sshr stream from remote".into());
        let silent = EndReason::NoOutput;
        assert!(windows_command_not_found(&silent, Some(9009), &[]));
        assert!(windows_command_not_found(&failed, Some(49), &lines(&["'/bin/sh' \u{fffd}\u{fffd}"])));
        let ps = lines(&["    + FullyQualifiedErrorId : CommandNotFoundException", ""]);
        assert!(windows_command_not_found(&failed, Some(1), &ps));
        // cmd under Win32-OpenSSH 9.8: "path not found" for /bin/sh, exit code 1.
        assert!(windows_command_not_found(&silent, Some(1), &lines(&["\u{fffd}\u{fffd}"])));
        let normal = [
            (&silent, Some(255), lines(&["ssh: connect to host box port 22: Connection refused"])),
            (&silent, Some(255), lines(&["me@box: Permission denied (publickey,password)."])),
            (&silent, Some(127), lines(&["sshr: 被控端未安装 SSHRemote.app"])),
            (&silent, Some(0), Vec::new()),
            (&silent, None, Vec::new()),
            (&failed, Some(1), lines(&["Error: protocol version mismatch"])),
            (&failed, Some(0), Vec::new()),
            (&failed, None, Vec::new()),
            (&EndReason::LocalQuit, Some(9009), Vec::new()),
        ];
        for (reason, code, stderr) in normal {
            assert!(!windows_command_not_found(reason, code, &stderr), "{reason:?} {code:?} {stderr:?}");
        }
    }

    #[test]
    fn windows_ssh_prefers_microsoft_openssh_in_order() {
        let newer = PathBuf::from("C:/Program Files/OpenSSH/ssh.exe");
        let system = PathBuf::from("C:/Windows/System32/OpenSSH/ssh.exe");
        let candidates = [newer.clone(), system.clone()];
        assert_eq!(windows_ssh_program(&candidates, |_| true), newer.to_string_lossy());
        assert_eq!(windows_ssh_program(&candidates, |p| p == system), system.to_string_lossy());
        assert_eq!(windows_ssh_program(&candidates, |_| false), "ssh.exe");
        assert_eq!(windows_ssh_program(&[], |_| true), "ssh.exe");
    }

    #[test]
    fn local_command_uses_cmd_on_windows() {
        let win = local_shell_command(r#""C:\x y\sshr.exe" host serve"#, Os::Windows);
        assert_eq!((win.program.as_str(), win.args.len()), ("cmd", 0));
        assert_eq!(win.raw_arg.as_deref(), Some(r#"/S /C ""C:\x y\sshr.exe" host serve""#));
        let mac = local_shell_command("echo hi", Os::MacOs);
        assert_eq!(mac, TransportCommand::new("sh", vec!["-c".into(), "echo hi".into()]));
    }

    #[test]
    fn default_remote_command_is_one_sh_word() {
        let script = host_bridge_script();
        assert!(!script.contains('\'') && !script.contains('\\'), "{script}");
        assert_eq!(remote_command(RemoteOs::Macos), format!("/bin/sh -c '{script}'"));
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
        let script = host_bridge_script().replace(HOST_EXE_CANDIDATES[0], "/nonexistent/sshr");
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(&script).env("HOME", home.path()).output().unwrap();
        assert_eq!(out.status.code(), Some(i32::from(HOST_MISSING_STATUS)));
        assert!(String::from_utf8_lossy(&out.stderr).contains("被控端未安装 SSHRemote.app"));
    }

    #[test]
    fn command_replaces_ssh() {
        let a = parse(&["--command", "host serve --stdio", "--headless", "--frames", "5"]).unwrap();
        assert_eq!(a.transport_command(true), local_shell_command("host serve --stdio", Os::current()));
        assert!(!a.detects_remote_os());
        assert!(a.headless);
        assert_eq!(a.frames, Some(5));
    }

    #[test]
    fn headless_and_frames_go_together() {
        assert!(parse(&["box", "--headless"]).is_err());
        assert!(parse(&["box", "--frames", "3"]).is_err());
        assert!(parse(&[]).is_err());
    }
}
