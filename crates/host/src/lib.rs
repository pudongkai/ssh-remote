//! sshr-host: the host side of sshr. `serve` runs sessions over a local
//! channel (Unix socket or named pipe) or stdio; `bridge` connects ssh's stdio
//! to that channel; `install` keeps the service running (a LaunchAgent on
//! macOS, which the Finder launch mode `launcher` also sets up; a scheduled
//! task on Windows).

pub mod bridge;
pub mod cli;
pub mod input_common;
pub mod install;
#[cfg(target_os = "macos")]
pub mod launcher;
pub mod logging;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod media;
pub mod platform;
pub mod server;
pub mod session;
#[cfg(target_os = "macos")]
pub mod term;
pub mod video;
pub mod windows;
