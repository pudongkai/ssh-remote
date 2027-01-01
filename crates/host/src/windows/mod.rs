//! Native Windows platform (`WinPlatform`). The colour conversion, the
//! display order and the input arithmetic are plain Rust and build on every
//! OS, so their tests run everywhere; everything else is Windows only.

#[cfg(windows)]
mod capture;
pub mod convert;
pub mod desktop;
pub mod displays;
#[cfg(windows)]
pub mod dpi;
pub mod gpu;
pub mod input;
#[cfg(windows)]
mod mf;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod power;
#[cfg(windows)]
pub mod session;
pub mod service;
pub mod system_paths;
#[cfg(windows)]
mod timer;

#[cfg(windows)]
pub use platform::WinPlatform;
