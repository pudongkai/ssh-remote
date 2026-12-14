//! Host command line, shared by the `sshr-host` executable and `sshr host`.

use std::ffi::OsString;
use std::process::ExitCode;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::platform::{create_platform, PlatformOptions};
use crate::{bridge, logging, server};

#[derive(Parser)]
#[command(name = "sshr-host", version, about = "sshr host: remote desktop over SSH")]
struct Cli {
    /// Without a subcommand (opened from Finder): install the service, request
    /// permissions and report the result in a dialog.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the host service (Unix socket, or one session over stdio).
    Serve {
        /// Run a single session on stdin/stdout instead of listening on the socket.
        #[arg(long)]
        stdio: bool,
        /// Use a synthetic video source and log input instead of injecting it.
        #[arg(long)]
        fake_capture: bool,
        /// Log to stderr instead of sshr-host.log in the log directory (socket mode).
        #[arg(long)]
        log_stderr: bool,
    },
    /// Forward stdin/stdout to the running service (invoked through ssh).
    Bridge,
    /// Print permission status and displays.
    Check,
    /// Install the LaunchAgent for this executable and (re)start the service.
    #[cfg(target_os = "macos")]
    Install,
    /// Stop the service and remove its LaunchAgent (the app and logs stay).
    #[cfg(target_os = "macos")]
    Uninstall,
}

/// Runs the host command line. `program` is how this executable reaches the
/// host commands (`["sshr-host"]` or `["sshr", "host"]`); `args` follow it.
/// The installed service is started the same way, with `serve` appended.
pub fn main(program: &[&str], args: Vec<OsString>) -> ExitCode {
    let name = program.join(" ");
    let matches = Cli::command().bin_name(name).get_matches_from(std::iter::once(OsString::new()).chain(args));
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    let service_prefix = &program[1..];
    let Some(command) = cli.command else {
        return launch(service_prefix);
    };
    match run(command, service_prefix) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = format!("{e:#}"), "exiting");
            ExitCode::FAILURE
        }
    }
}

#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn run(command: Command, service_prefix: &[&str]) -> Result<()> {
    match command {
        Command::Serve { stdio, fake_capture, log_stderr } => {
            init_serve_logging(stdio || log_stderr);
            let platform = create_platform(PlatformOptions { fake_capture });
            if stdio {
                server::serve_stdio(platform)
            } else {
                // The service's own TCC state can differ from what `check` reports in a terminal.
                let perms = platform.permissions();
                tracing::info!(screen = perms.screen, accessibility = perms.accessibility, "permissions at startup");
                server::serve_socket(&server::endpoint()?, platform)
            }
        }
        Command::Bridge => {
            // stderr travels back over ssh; keep it quiet unless something is wrong.
            logging::init_stderr("warn");
            bridge::run_bridge(&server::endpoint()?)
        }
        Command::Check => {
            logging::init_stderr("warn");
            check()
        }
        #[cfg(target_os = "macos")]
        Command::Install => {
            logging::init_stderr("info");
            crate::install::install(service_prefix).map(drop)
        }
        #[cfg(target_os = "macos")]
        Command::Uninstall => {
            logging::init_stderr("info");
            crate::install::uninstall()
        }
    }
}

/// Finder launch: stderr is not visible, so log to the service's log file.
#[cfg(target_os = "macos")]
fn launch(service_prefix: &[&str]) -> ExitCode {
    init_serve_logging(false);
    crate::launcher::run(service_prefix);
    ExitCode::SUCCESS
}

#[cfg(not(target_os = "macos"))]
fn launch(_service_prefix: &[&str]) -> ExitCode {
    let _ = Cli::command().print_help();
    ExitCode::from(2)
}

/// Logs to `sshr-host.log` in the log directory, or stderr when asked or when
/// that directory is unknown.
pub fn init_serve_logging(to_stderr: bool) {
    match logging::default_log_file() {
        Some(path) if !to_stderr => logging::init_file(&path, "info"),
        _ => logging::init_stderr("info"),
    }
}

fn check() -> Result<()> {
    let platform = create_platform(PlatformOptions::default());
    let perms = platform.permissions();
    let status = |ok: bool| if ok { "granted" } else { "NOT granted" };
    println!("screen recording: {}", status(perms.screen));
    println!("accessibility:    {}", status(perms.accessibility));
    match platform.displays() {
        Ok(displays) => {
            for (i, d) in displays.iter().enumerate() {
                println!("display {i}: id {} {}x{} pt @{}x", d.id, d.width_pt, d.height_pt, d.scale);
            }
        }
        Err(e) => println!("displays: unavailable ({e:#})"),
    }
    Ok(())
}
