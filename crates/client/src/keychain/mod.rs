//! SSH passwords the user chose to remember: the login keychain on macOS,
//! Windows Credential Manager on Windows, keyed by the ssh target.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{forget, load, save};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::{forget, load, save};

/// Service name in the keychain, and prefix of the Windows credential's target name.
const SERVICE: &str = "SSH Remote (ssh password)";

/// Name of the password store as the user knows it.
pub const STORE_NAME: &str = if cfg!(windows) { "Windows 凭据管理器" } else { "钥匙串" };
