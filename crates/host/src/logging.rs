//! tracing setup. stdout carries the protocol, so logs never go there.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub use sshr_proto::logging::init_stderr;
use sshr_proto::logging::env_filter;

/// Default log file for the background service.
pub fn default_log_file() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Logs/sshr-host.log"))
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
