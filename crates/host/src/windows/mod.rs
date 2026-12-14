//! Native Windows platform (`WinPlatform`). The colour conversion and the
//! display order are plain Rust and build on every OS, so their tests run
//! everywhere; everything else is Windows only.

#[cfg(windows)]
mod capture;
pub mod convert;
pub mod displays;
#[cfg(windows)]
pub mod dpi;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod power;
#[cfg(windows)]
pub mod session;

#[cfg(windows)]
pub use platform::WinPlatform;
