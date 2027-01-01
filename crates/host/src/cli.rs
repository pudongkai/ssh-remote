//! Host command line, shared by the `sshr-host` executable and `sshr host`.

use std::ffi::OsString;
use std::process::ExitCode;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

#[cfg(windows)]
use sshr_proto::paths::HOST_LOG_FILE;
#[cfg(target_os = "macos")]
use sshr_proto::paths::SESSIOND_LOG_FILE;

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
        /// Listen on the machine-wide pipe for administrators (started by the system service).
        #[cfg(windows)]
        #[arg(long, hide = true)]
        system: bool,
    },
    /// Forward stdin/stdout to the running service (invoked through ssh).
    Bridge,
    /// Run the terminal session service (started by its LaunchAgent).
    #[cfg(target_os = "macos")]
    Sessiond {
        /// Log to stderr instead of sshr-sessiond.log in the log directory.
        #[arg(long)]
        log_stderr: bool,
    },
    /// Forward stdin/stdout to the terminal session service (invoked through ssh).
    #[cfg(target_os = "macos")]
    TermBridge,
    /// Print permission (macOS) or session (Windows) status and displays.
    Check,
    /// Set up the service for this executable (a LaunchAgent on macOS, a
    /// scheduled task started at logon on Windows) and (re)start it.
    #[cfg(any(target_os = "macos", windows))]
    Install,
    /// Stop the service and remove its LaunchAgent or scheduled task (the app and logs stay).
    #[cfg(any(target_os = "macos", windows))]
    Uninstall,
    /// Run the Windows system service (started by the service control manager).
    #[cfg(windows)]
    #[command(hide = true)]
    Service,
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
            if !e.is::<bridge::Explained>() {
                tracing::error!(error = format!("{e:#}"), "exiting");
            }
            ExitCode::from(failure_status(&e))
        }
    }
}

/// Exit status for a failed command: `NEEDS_ADMIN_EXIT` when only an
/// administrator can update the system service, 1 otherwise.
fn failure_status(e: &anyhow::Error) -> u8 {
    if e.is::<crate::install::SystemServiceNeedsAdmin>() {
        crate::install::NEEDS_ADMIN_EXIT
    } else {
        1
    }
}

fn run(command: Command, service_prefix: &[&str]) -> Result<()> {
    match command {
        Command::Serve {
            stdio,
            fake_capture,
            log_stderr,
            #[cfg(windows)]
            system,
        } => {
            #[cfg(windows)]
            let log_file = if system { logging::system_log_file(HOST_LOG_FILE) } else { logging::default_log_file() };
            #[cfg(not(windows))]
            let log_file = logging::default_log_file();
            logging::init_file_or_stderr(log_file, stdio || log_stderr);
            #[cfg(windows)]
            crate::windows::dpi::set_per_monitor_v2();
            let platform = create_platform(PlatformOptions { fake_capture });
            if stdio {
                server::serve_stdio(platform)
            } else {
                // The service's own TCC state can differ from what `check` reports in a terminal.
                let perms = platform.permissions();
                tracing::info!(screen = perms.screen, accessibility = perms.accessibility, "permissions at startup");
                #[cfg(windows)]
                let channel = if system { server::Channel::system() } else { server::Channel::user()? };
                #[cfg(not(windows))]
                let channel = server::Channel::user()?;
                server::serve_socket(&channel, platform)
            }
        }
        Command::Bridge => {
            // stderr travels back over ssh; keep it quiet unless something is wrong.
            logging::init_stderr("warn");
            bridge::run_bridge(&bridge::channel()?)
        }
        #[cfg(target_os = "macos")]
        Command::Sessiond { log_stderr } => {
            logging::init_file_or_stderr(logging::log_file(SESSIOND_LOG_FILE), log_stderr);
            crate::term::daemon::run()
        }
        #[cfg(target_os = "macos")]
        Command::TermBridge => {
            logging::init_stderr("warn");
            crate::term::bridge::run()
        }
        Command::Check => {
            logging::init_stderr("warn");
            check()
        }
        #[cfg(any(target_os = "macos", windows))]
        Command::Install => {
            logging::init_stderr("info");
            print_notice(crate::install::running_sessions().notice());
            crate::install::install(service_prefix).map(drop)
        }
        #[cfg(any(target_os = "macos", windows))]
        Command::Uninstall => {
            logging::init_stderr("info");
            print_notice(crate::install::running_sessions().stop_notice());
            crate::install::uninstall(service_prefix)
        }
        #[cfg(windows)]
        Command::Service => crate::windows::service::run(service_prefix),
    }
}

/// Tells the user what happens to running terminal sessions, without asking.
#[cfg(any(target_os = "macos", windows))]
fn print_notice(notice: Option<String>) {
    if let Some(notice) = notice {
        eprintln!("sshr: {notice}");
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

/// Logs, panics included, to `sshr-host.log` in the log directory, or to
/// stderr when asked or when that directory is unknown.
pub fn init_serve_logging(to_stderr: bool) {
    logging::init_file_or_stderr(logging::default_log_file(), to_stderr);
}

#[cfg(not(windows))]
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
    #[cfg(target_os = "macos")]
    print_services();
    Ok(())
}

/// State of both LaunchAgents.
#[cfg(target_os = "macos")]
fn print_services() {
    use crate::install::{self, sessiond};
    let services = [(install::LABEL, install::running_pid()), (sessiond::LABEL, sessiond::running_pid())];
    for (label, pid) in services {
        match pid {
            Some(pid) => println!("{label}: running (pid {pid})"),
            None => println!("{label}: NOT running"),
        }
    }
}

/// Where the process runs, what it sees, and the state of the service.
#[cfg(windows)]
fn check() -> Result<()> {
    use crate::windows::{displays, dpi, session::SessionState};
    dpi::set_per_monitor_v2();
    println!("system:          {}", windows_version().unwrap_or_else(|| "unknown".into()));
    let state = SessionState::current();
    let session = state.process_session.map_or("unknown".into(), |s| s.to_string());
    let where_ = if state.on_console() { "ok" } else { "NOT the console session (session 0, remote desktop or switched user)" };
    println!("session:         {session}, active console session {} ({where_})", state.console_session);
    let desktop = state.input_desktop.as_deref().unwrap_or("unreadable (a secure desktop, or not the console session)");
    println!("input desktop:   {desktop}");
    println!("DPI awareness:   {}", dpi::describe());
    match displays::enumerate() {
        Ok(monitors) => print_monitors(&monitors),
        Err(e) => println!("displays:        unavailable ({e})"),
    }
    let system_service = print_system_service_status();
    if !system_service {
        print_service_status();
        println!("note: without the system service, input does not reach windows of programs running as administrator, the lock screen or UAC prompts.");
    }
    Ok(())
}

/// State, version and pipe of the system service; returns whether it is installed.
#[cfg(windows)]
fn print_system_service_status() -> bool {
    use crate::install;
    use crate::windows::system_paths::SERVICE_NAME;
    use windows_service::service::ServiceState;
    let state = match install::system_service_state() {
        Ok(None) => {
            println!("system service:  {SERVICE_NAME} not installed");
            return false;
        }
        Ok(Some(ServiceState::Running)) => "running".to_string(),
        Ok(Some(ServiceState::Stopped)) => "stopped".to_string(),
        Ok(Some(other)) => format!("{other:?}"),
        Err(e) => format!("unknown ({e:#})"),
    };
    println!("system service:  {SERVICE_NAME} {state}");
    let exe = install::installed_exe().map_or_else(|e| format!("unknown ({e:#})"), |p| p.display().to_string());
    let version = install::installed_version().unwrap_or_else(|e| format!("unknown ({e:#})"));
    println!("system exe:      {exe}, version {version}");
    let endpoint = sshr_proto::local_ipc::system_host_endpoint();
    println!("system pipe:     {endpoint} ({})", system_pipe_check(&endpoint));
    true
}

/// Result of connecting to the system pipe and checking that SYSTEM owns it.
#[cfg(windows)]
fn system_pipe_check(endpoint: &sshr_proto::local_ipc::Endpoint) -> String {
    /// `ERROR_ACCESS_DENIED`: the pipe's DACL lets only elevated administrators in.
    const ACCESS_DENIED: i32 = 5;
    match sshr_proto::local_ipc::LocalStream::connect_system(endpoint) {
        Ok(_) => "owner SYSTEM, connected".into(),
        Err(e) if e.raw_os_error() == Some(ACCESS_DENIED) => {
            format!("access denied, run this check as administrator ({e})")
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => format!("owner check FAILED: {e}"),
        Err(e) => format!("cannot connect: {e}"),
    }
}

#[cfg(windows)]
fn print_monitors(monitors: &[crate::windows::displays::Monitor]) {
    for (i, m) in monitors.iter().enumerate() {
        let primary = if m.is_primary() { ", primary" } else { "" };
        println!(
            "display {i}:       {} {}x{} px at ({}, {}), scale {}, rotation {}, adapter {}{primary}",
            m.device,
            m.width,
            m.height,
            m.left,
            m.top,
            m.scale,
            m.rotation.degrees(),
            m.adapter
        );
    }
}

#[cfg(windows)]
fn print_service_status() {
    use crate::install;
    let yes_no = |ok: bool, yes: &'static str, no: &'static str| if ok { yes } else { no };
    match install::Layout::current() {
        Ok(layout) => {
            let registered = yes_no(install::task_registered(), "registered", "NOT registered");
            println!("scheduled task:  \"{}\" {registered}", layout.task_name);
            println!("service exe:     {}", layout.exe.display());
        }
        Err(e) => println!("scheduled task:  unknown ({e:#})"),
    }
    match server::endpoint() {
        Ok(endpoint) => {
            let listening = sshr_proto::local_ipc::endpoint_exists(&endpoint);
            let running = yes_no(listening, "service running", "service NOT running");
            println!("pipe:            {endpoint} ({running})");
        }
        Err(e) => println!("pipe:            unknown ({e:#})"),
    }
    println!("sshd:            {}", yes_no(install::sshd_listening(), "listening on 127.0.0.1:22", "NOT listening on 127.0.0.1:22"));
}

/// Version number from `ver`, e.g. `10.0.22631.4602`; the words around it
/// are localized.
#[cfg(windows)]
fn windows_version() -> Option<String> {
    let mut cmd = std::process::Command::new("cmd.exe");
    cmd.args(["/d", "/c", "ver"]);
    let out = sshr_proto::process::configure_background(&mut cmd).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text.split(|c: char| !(c.is_ascii_digit() || c == '.')).find(|w| w.matches('.').count() >= 2)?;
    Some(format!("Windows {version}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::{SystemServiceNeedsAdmin, NEEDS_ADMIN_EXIT};

    #[test]
    fn refused_system_service_update_has_its_own_exit_status() {
        assert_eq!(failure_status(&anyhow::Error::new(SystemServiceNeedsAdmin)), NEEDS_ADMIN_EXIT);
        assert_eq!(failure_status(&anyhow::Error::new(SystemServiceNeedsAdmin).context("install")), NEEDS_ADMIN_EXIT);
        assert_eq!(failure_status(&anyhow::anyhow!("other")), 1);
        assert_eq!(failure_status(&anyhow::Error::new(bridge::Explained)), 1);
        assert_ne!(NEEDS_ADMIN_EXIT, 1);
    }
}
