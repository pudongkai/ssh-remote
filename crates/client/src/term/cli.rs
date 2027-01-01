//! Arguments of `sshr term`.

use std::ffi::OsString;
use std::process::ExitCode;

use clap::Parser;

use crate::cli::{Args, RemoteOs, TERM_COMMAND};

/// Log file of `sshr term`, whose terminal shows the session.
#[cfg(unix)]
const LOG_FILE: &str = "sshr-term.log";

#[derive(Debug, Parser)]
#[command(
    name = TERM_COMMAND,
    bin_name = "sshr term",
    about = "Claude Code sessions and shells on a remote Mac, kept running there between connections",
    after_help = "Ctrl+] in a session goes back to the list."
)]
pub struct TermArgs {
    /// ssh destination, e.g. user@host or a Host alias from ~/.ssh/config.
    #[arg(required_unless_present = "command")]
    pub target: Option<String>,

    /// Start a session: `--new claude <DIR>` or `--new shell [DIR]`. DIR is on
    /// the remote Mac; quote `~` so that it is not replaced locally.
    #[arg(long, num_args = 1..=2, value_names = ["claude|shell", "DIR"], conflicts_with = "attach")]
    pub new: Option<Vec<String>>,

    /// Open the session with this id.
    #[arg(long, value_name = "ID")]
    pub attach: Option<u64>,

    /// Remote command, run with `term-bridge` appended [default: `sshr host`
    /// from SSHRemote.app in /Applications, then ~/Applications].
    #[arg(long)]
    pub remote_cmd: Option<String>,

    /// ssh executable [default: ssh].
    #[arg(long, value_name = "PATH")]
    pub ssh_program: Option<String>,

    /// Extra ssh option, passed as `-o <opt>`. Repeatable.
    #[arg(long = "ssh-option", value_name = "OPT")]
    pub ssh_options: Vec<String>,

    /// Run this shell command instead of ssh; its stdio carries the protocol.
    #[arg(long)]
    pub command: Option<String>,
}

impl TermArgs {
    /// The equivalent connection arguments of the remote desktop client.
    pub fn connection(&self) -> Args {
        Args {
            remote_cmd: self.remote_cmd.clone(),
            ssh_program: self.ssh_program.clone(),
            ssh_options: self.ssh_options.clone(),
            command: self.command.clone(),
            ..Args::for_target(self.target.as_deref().unwrap_or_default(), Default::default(), 0, RemoteOs::Macos)
        }
    }
}

/// `argv` starts with the subcommand's own name.
pub fn main(argv: Vec<OsString>) -> ExitCode {
    let args = TermArgs::parse_from(argv);
    run(&args)
}

#[cfg(unix)]
fn run(args: &TermArgs) -> ExitCode {
    let log = sshr_proto::paths::log_dir().ok().map(|dir| dir.join(LOG_FILE));
    sshr_host::logging::init_file_or_stderr(log, false);
    super::shell::run(args)
}

#[cfg(not(unix))]
fn run(args: &TermArgs) -> ExitCode {
    tracing::debug!(connection = ?args.connection(), new = ?args.new, attach = args.attach, "not supported");
    eprintln!("sshr term 目前只能在 macOS 上使用，Windows 请用主界面的“终端”。");
    ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options() {
        let parse = |args: &[&str]| TermArgs::try_parse_from(std::iter::once("term").chain(args.iter().copied()));
        let args = parse(&["me@box", "--new", "claude", "~/a b", "--ssh-option", "Port=2222"]).unwrap();
        assert_eq!(args.new.as_deref(), Some(&["claude".to_string(), "~/a b".to_string()][..]));
        let command = args.connection().term_command(false);
        assert!(command.args.contains(&"Port=2222".to_string()) && command.args.contains(&"me@box".to_string()));
        assert_eq!(parse(&["me@box", "--attach", "7"]).unwrap().attach, Some(7));
        assert!(parse(&["me@box", "--attach", "7", "--new", "shell"]).is_err());
        assert!(parse(&[]).is_err());
    }
}
