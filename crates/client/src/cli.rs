//! Command line options and the transport command they produce.

use clap::Parser;
use sshr_proto::Quality;

/// First argument that switches `sshr` to the host side (`sshr host serve` ...).
pub const HOST_COMMAND: &str = "host";

/// Where the app is looked for on the remote machine, in order.
const HOST_EXE_CANDIDATES: [&str; 2] = [
    "/Applications/SSHRemote.app/Contents/MacOS/sshr",
    "$HOME/Applications/SSHRemote.app/Contents/MacOS/sshr",
];

/// Exit status of the default remote command when the host app is missing
/// (the shell's "command not found").
const HOST_MISSING_STATUS: u8 = 127;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "sshr",
    version,
    about = "Remote desktop for macOS over ssh",
    after_help = "Host side (the Mac being controlled): sshr host --help"
)]
pub struct Args {
    /// ssh destination, e.g. user@host or a Host alias from ~/.ssh/config.
    #[arg(required_unless_present = "command")]
    pub target: Option<String>,

    /// Index of the remote display to show.
    #[arg(long, default_value_t = 0)]
    pub display: u32,

    /// Video quality: standard (up to 1920 px wide), high (up to 2560) or
    /// original (native resolution). The 设置 menu changes it while connected.
    #[arg(long, default_value = "high", value_parser = parse_quality)]
    pub quality: Quality,

    /// Frame rate (the host allows at most 60). The 设置 menu changes it while connected.
    #[arg(long, default_value_t = 30)]
    pub fps: u32,

    /// Remote command, run with `bridge` appended, e.g. "~/bin/sshr host" or
    /// a standalone sshr-host [default: `sshr host` from SSHRemote.app in
    /// /Applications, then ~/Applications].
    #[arg(long)]
    pub remote_cmd: Option<String>,

    /// Extra ssh option, passed as `-o <opt>`. Repeatable.
    #[arg(long = "ssh-option", value_name = "OPT")]
    pub ssh_options: Vec<String>,

    /// Run this shell command instead of ssh; its stdio carries the protocol.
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
    pub fn for_target(target: &str, quality: Quality, fps: u32) -> Args {
        Args {
            target: Some(target.to_string()),
            display: 0,
            quality,
            fps,
            remote_cmd: None,
            ssh_options: Vec::new(),
            command: None,
            headless: false,
            frames: None,
        }
    }

    /// Program and arguments of the process that carries the protocol on its stdio.
    /// `batch_mode` makes ssh fail instead of prompting for a password or host
    /// key, for when there is no terminal to answer on.
    pub fn transport_command(&self, batch_mode: bool) -> (String, Vec<String>) {
        if let Some(cmd) = &self.command {
            return ("sh".into(), vec!["-c".into(), cmd.clone()]);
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
            None => args.push(default_remote_command()),
        }
        ("ssh".into(), args)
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

/// The remote command line for ssh. ssh hands it to the remote login shell,
/// which may be fish or zsh, so the script runs under an explicit `/bin/sh`.
fn default_remote_command() -> String {
    format!("/bin/sh -c {}", sh_single_quote(&host_bridge_script()))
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
        let (prog, args) = a.transport_command(false);
        assert_eq!(prog, "ssh");
        let remote = default_remote_command();
        assert_eq!(args, ["-T", "-o", "Compression=no", "-o", "Port=2222", "-o", "User=x", "me@box", remote.as_str()]);
        assert_eq!((a.display, a.quality, a.fps), (0, Quality::High, 30));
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
        let (_, args) = a.transport_command(true);
        assert_eq!(args, ["-T", "-o", "Compression=no", "-o", "BatchMode=yes", "me@box", "~/bin/sshr-host", "bridge"]);
    }

    #[test]
    fn default_remote_command_is_one_sh_word() {
        let script = host_bridge_script();
        assert!(!script.contains('\'') && !script.contains('\\'), "{script}");
        assert_eq!(default_remote_command(), format!("/bin/sh -c '{script}'"));
        for candidate in HOST_EXE_CANDIDATES {
            assert!(script.contains(&format!("\"{candidate}\"")), "{script}");
        }
        assert!(script.contains("exec \"$p\" host bridge;"), "{script}");
        assert!(script.ends_with("exit 127"), "{script}");
    }

    /// A shell must read the quoted word back as exactly the original text.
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
        assert_eq!(a.transport_command(true), ("sh".into(), vec!["-c".into(), "host serve --stdio".into()]));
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
