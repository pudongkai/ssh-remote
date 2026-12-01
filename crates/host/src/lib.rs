//! sshr-host: the host side of sshr. `serve` runs sessions over a local Unix
//! socket (or stdio); `bridge` connects ssh's stdio to that socket; `install`
//! sets it up as a LaunchAgent, which the Finder launch mode (`launcher`) also does.

pub mod bridge;
pub mod cli;
#[cfg(target_os = "macos")]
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
pub mod video;
