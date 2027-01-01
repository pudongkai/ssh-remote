//! tracing setup. stdout carries the protocol, so logs never go there.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub use sshr_proto::logging::init_stderr;
use sshr_proto::logging::env_filter;

/// Default log file for the background service.
pub fn default_log_file() -> Option<PathBuf> {
    log_file(sshr_proto::paths::HOST_LOG_FILE)
}

/// Log file `name` in the user's log directory.
pub fn log_file(name: &str) -> Option<PathBuf> {
    sshr_proto::paths::log_dir().ok().map(|dir| dir.join(name))
}

/// Log file `name` in the system service's log directory
/// (`%ProgramData%\SSHRemote\logs`), after `prepare_system_dirs` made it
/// and its parent trusted and protected; `None` when that fails.
#[cfg(windows)]
pub fn system_log_file(name: &str) -> Option<PathBuf> {
    use crate::windows::system_paths::{prepare_system_dirs, SystemDirs};
    let dir = SystemDirs::current().map_err(anyhow::Error::from).and_then(|dirs| {
        prepare_system_dirs(&dirs)?;
        Ok(dirs.log)
    });
    match dir {
        Ok(dir) => Some(dir.join(name)),
        Err(e) => {
            eprintln!("cannot prepare the system log directory: {e:#}");
            None
        }
    }
}

/// Logs, panics included, to `file`, or to stderr when asked or when there
/// is no file.
pub fn init_file_or_stderr(file: Option<PathBuf>, to_stderr: bool) {
    match file {
        Some(path) if !to_stderr => {
            init_file(&path, "info");
            log_panics_to(path);
        }
        _ => init_stderr("info"),
    }
}

/// Appends logs to `path`, falling back to stderr if it cannot be opened.
pub fn init_file(path: &Path, default: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(file) => tracing_subscriber::fmt()
            .with_env_filter(env_filter(default))
            .with_ansi(false)
            .with_writer(Mutex::new(file))
            .init(),
        Err(e) => {
            init_stderr(default);
            tracing::warn!(path = %path.display(), error = %e, "cannot open log file, logging to stderr");
        }
    }
}

/// Also appends panics to `path`: a service started by Windows Task Scheduler
/// has no stderr that ends up anywhere. The previous hook still runs.
pub fn log_panics_to(path: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let thread = std::thread::current();
            let backtrace = std::backtrace::Backtrace::force_capture();
            let _ = writeln!(file, "PANIC in thread {}: {info}\n{backtrace}", thread.name().unwrap_or("unnamed"));
        }
        previous(info);
    }));
}
