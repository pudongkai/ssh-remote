//! Per-user directories of both apps.
//!
//! | Use | macOS (and other Unix) | Windows |
//! | --- | --- | --- |
//! | data (`host.sock`, `host.build`, LaunchAgent plist) | `~/Library/Application Support/sshr` | `%LOCALAPPDATA%\sshr` |
//! | config (`client.conf`) | `~/Library/Application Support/sshr` | `%APPDATA%\sshr` |
//! | logs | `~/Library/Logs` | `%LOCALAPPDATA%\sshr\logs` |
//!
//! Windows profile folders are private to their user by default, so the
//! directories get no extra permission check there.

use std::io;
use std::path::{Path, PathBuf};

/// Log file of the background host service, inside `log_dir()`.
pub const HOST_LOG_FILE: &str = "sshr-host.log";

/// Log file of the terminal session service, inside `log_dir()`.
pub const SESSIOND_LOG_FILE: &str = "sshr-sessiond.log";

/// Windows GUI executable, which runs without a console window.
pub const WINDOWS_GUI_EXE: &str = "SSHRemote.exe";

/// Windows console executable, used by `sshd`, the command line and as the
/// askpass helper.
pub const WINDOWS_CONSOLE_EXE: &str = "sshr.exe";

/// Directories of one user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    pub data: PathBuf,
    pub config: PathBuf,
    pub log: PathBuf,
}

impl Dirs {
    /// Layout under a Unix home directory.
    pub fn unix(home: &Path) -> Dirs {
        let support = home.join("Library/Application Support/sshr");
        Dirs { data: support.clone(), config: support, log: home.join("Library/Logs") }
    }

    /// Layout under the Windows local and roaming application data folders.
    pub fn windows(local_app_data: &Path, roaming_app_data: &Path) -> Dirs {
        let data = local_app_data.join("sshr");
        Dirs { log: data.join("logs"), data, config: roaming_app_data.join("sshr") }
    }

    /// Directories of the current user.
    pub fn current() -> io::Result<Dirs> {
        platform_dirs()
    }
}

/// Machine-local data: the host socket and build stamp, the LaunchAgent plist.
pub fn data_dir() -> io::Result<PathBuf> {
    Ok(Dirs::current()?.data)
}

/// User settings (`client.conf`).
pub fn config_dir() -> io::Result<PathBuf> {
    Ok(Dirs::current()?.config)
}

/// Where the apps write their log files.
pub fn log_dir() -> io::Result<PathBuf> {
    Ok(Dirs::current()?.log)
}

/// `$HOME`, for macOS locations outside `Dirs` such as `~/Library/LaunchAgents`.
#[cfg(not(windows))]
pub fn home_dir() -> io::Result<PathBuf> {
    match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => Ok(PathBuf::from(home)),
        _ => Err(io::Error::new(io::ErrorKind::NotFound, "HOME is not set")),
    }
}

#[cfg(not(windows))]
fn platform_dirs() -> io::Result<Dirs> {
    Ok(Dirs::unix(&home_dir()?))
}

#[cfg(windows)]
fn platform_dirs() -> io::Result<Dirs> {
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData};
    let local = known_folder(&FOLDERID_LocalAppData, "LOCALAPPDATA")?;
    let roaming = known_folder(&FOLDERID_RoamingAppData, "APPDATA")?;
    Ok(Dirs::windows(&local, &roaming))
}

/// The shell's known folder, else the environment variable that normally
/// holds the same path.
#[cfg(windows)]
pub fn known_folder(id: &windows::core::GUID, env: &str) -> io::Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned buffer is a NUL-terminated string owned by the
    // caller; it is copied before being freed with CoTaskMemFree.
    let shell = unsafe {
        SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).map(|ptr| {
            let path = ptr.to_string();
            CoTaskMemFree(Some(ptr.0 as *const _));
            path
        })
    };
    match shell {
        Ok(Ok(path)) if !path.is_empty() => return Ok(PathBuf::from(path)),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, env, "SHGetKnownFolderPath failed, using the environment"),
    }
    match std::env::var_os(env) {
        Some(path) if !path.is_empty() => Ok(PathBuf::from(path)),
        _ => Err(io::Error::new(io::ErrorKind::NotFound, format!("{env} is not set"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_layout() {
        let dirs = Dirs::unix(Path::new("/Users/x"));
        assert_eq!(dirs.data, Path::new("/Users/x/Library/Application Support/sshr"));
        assert_eq!(dirs.config, Path::new("/Users/x/Library/Application Support/sshr"));
        assert_eq!(dirs.log, Path::new("/Users/x/Library/Logs"));
    }

    /// The macOS paths are exactly the ones used before `paths` existed.
    #[cfg(not(windows))]
    #[test]
    fn current_dirs_match_the_original_home_paths() {
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
        assert_eq!(home_dir().unwrap(), home);
        assert_eq!(data_dir().unwrap(), home.join("Library/Application Support/sshr"));
        assert_eq!(config_dir().unwrap(), home.join("Library/Application Support/sshr"));
        assert_eq!(log_dir().unwrap().join(HOST_LOG_FILE), home.join("Library/Logs/sshr-host.log"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_layout() {
        let dirs = Dirs::windows(Path::new(r"C:\Users\x\AppData\Local"), Path::new(r"C:\Users\x\AppData\Roaming"));
        assert_eq!(dirs.data, Path::new(r"C:\Users\x\AppData\Local\sshr"));
        assert_eq!(dirs.config, Path::new(r"C:\Users\x\AppData\Roaming\sshr"));
        assert_eq!(dirs.log, Path::new(r"C:\Users\x\AppData\Local\sshr\logs"));
        let current = Dirs::current().unwrap();
        assert!(current.data.ends_with("sshr") && current.data.is_absolute(), "{current:?}");
    }
}
