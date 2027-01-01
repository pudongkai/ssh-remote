//! sshr: remote desktop controller. Starts ssh (or `--command`), shows the
//! remote screen, forwards keyboard and mouse input and syncs the clipboard
//! (`SSHR_PASTEBOARD` selects a private pasteboard instead of the system one).
//! Without arguments (opened from Finder or the Start menu) it shows the home window.
//!
//! The library holds the whole program so the `sshr` and (Windows GUI)
//! `sshremote` executables share one entry point, `main`.

mod app;
mod askpass;
mod aspect;
mod banner;
mod caps_lock;
mod cli;
mod decode;
mod egui_window;
mod fonts;
mod geometry;
mod gpu;
mod headless;
mod home;
mod host_service;
mod input;
mod keychain;
mod launcher;
mod menu;
mod prefs;
mod remote;
mod reopen;
mod render;
mod session;
mod single_instance;
mod term;
mod theme;
mod tray;
mod view;
mod widgets;

use std::io::IsTerminal;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use sshr_clipboard::NativeClipboard;
use sshr_proto::Hello;

use crate::decode::FrameSlot;
use crate::session::{EndReason, EventSink, Session};

/// Entry point of both executables.
pub fn main() -> ExitCode {
    if let Some(socket) = std::env::var_os(askpass::SOCKET_ENV) {
        let prompt = std::env::args().nth(1).unwrap_or_default();
        return askpass::helper_main(&sshr_proto::local_ipc::Endpoint::new(socket), &prompt);
    }
    let argv = sshr_proto::dialog::args_without_psn();
    if argv.get(1).is_some_and(|a| a == cli::HOST_COMMAND) {
        return run_host(argv.into_iter().skip(2).collect());
    }
    if argv.get(1).is_some_and(|a| a == cli::TERM_COMMAND) {
        return term::cli::main(argv.into_iter().skip(1).collect());
    }
    if argv.len() <= 1 {
        return launcher::run();
    }
    sshr_proto::logging::init_stderr("info");
    let args = cli::Args::parse_from(argv);
    let result = if args.headless { run_headless(&args) } else { run_window(&args).map(|o| o.reason.is_clean()) };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            tracing::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

/// `sshr host ...`: the host side (service, bridge, install), which sets up
/// its own logging.
pub fn run_host(args: Vec<std::ffi::OsString>) -> ExitCode {
    sshr_host::cli::main(&["sshr", cli::HOST_COMMAND], args)
}

/// How a windowed session ended.
pub struct Outcome {
    pub reason: EndReason,
    /// Last stderr lines of ssh (or `--command`).
    pub stderr: Vec<String>,
    /// Exit code of ssh (or `--command`) when it exited normally.
    pub exit_code: Option<i32>,
}

impl Outcome {
    /// Collects the result once `process` has been stopped.
    pub(crate) fn of(reason: EndReason, process: &remote::RemoteProcess) -> Outcome {
        Outcome { reason, stderr: process.stderr_tail().lines(), exit_code: process.exit_code() }
    }

    /// Whether the session failed because a Windows shell (cmd or
    /// PowerShell) on the remote end could not find the command.
    pub fn windows_command_missing(&self) -> bool {
        cli::windows_command_not_found(&self.reason, self.exit_code, &self.stderr)
    }
}

/// Starts a session. With `askpass`, ssh's questions go to it instead of
/// failing for lack of a terminal.
pub(crate) fn start_session(
    args: &cli::Args,
    askpass: Option<&askpass::Responder>,
    slot: Arc<FrameSlot>,
    sink: EventSink,
) -> Result<Session> {
    let hello = Hello::new(args.display, args.quality, args.fps);
    let batch_mode = askpass.is_none() && !std::io::stdin().is_terminal();
    let env = askpass.map(askpass::Responder::env).unwrap_or_default();
    let command = args.transport_command(batch_mode);
    if cfg!(windows) && args.command.is_none() {
        remote::log_ssh_version(&command.program);
    }
    Session::start(command, &env, hello, slot, Box::new(NativeClipboard::from_env()), sink)
}

/// `--headless --frames N`. Returns whether N frames were decoded and the session ended cleanly.
fn run_headless(args: &cli::Args) -> Result<bool> {
    let frames = args.frames.unwrap_or(1);
    let (tx, rx) = crossbeam_channel::unbounded();
    let sink: EventSink = Arc::new(move |e| {
        let _ = tx.send(e);
    });
    let session = start_session(args, None, Arc::default(), sink)?;
    Ok(headless::run(session, rx, frames))
}

/// Shows the remote screen in a window until either side ends the session.
pub fn run_window(args: &cli::Args) -> Result<Outcome> {
    app::run_cli(args)
}
