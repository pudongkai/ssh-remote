//! Names and machine-wide directories of the Windows system service. The
//! layout is plain Rust and builds on every OS; resolving the folders and
//! asking the service control manager are Windows only.

use std::path::{Path, PathBuf};

/// Name of the system service in the service control manager.
pub const SERVICE_NAME: &str = "SSHRemoteHost";

/// Folder of the app under Program Files and ProgramData.
const APP_FOLDER: &str = "SSHRemote";

/// Directories of the system service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemDirs {
    /// `%ProgramFiles%\SSHRemote`: the copy of the executable the service
    /// runs, which only administrators can change.
    pub install: PathBuf,
    /// `%ProgramData%\SSHRemote`.
    pub data: PathBuf,
    /// `%ProgramData%\SSHRemote\logs`: logs of the service and its host.
    pub log: PathBuf,
}

impl SystemDirs {
    /// Layout under the Program Files and ProgramData folders.
    pub fn new(program_files: &Path, program_data: &Path) -> SystemDirs {
        let data = program_data.join(APP_FOLDER);
        SystemDirs { install: program_files.join(APP_FOLDER), log: data.join("logs"), data }
    }

    /// Directories on this machine.
    #[cfg(windows)]
    pub fn current() -> std::io::Result<SystemDirs> {
        use windows::Win32::UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles};
        use sshr_proto::paths::known_folder;
        let program_files = known_folder(&FOLDERID_ProgramFiles, "ProgramFiles")?;
        let program_data = known_folder(&FOLDERID_ProgramData, "ProgramData")?;
        Ok(SystemDirs::new(&program_files, &program_data))
    }
}

/// Whether the system service is registered. Only "service does not exist"
/// counts as not installed: a user without the right to query it (e.g. an
/// ssh network logon) still must not fall back to their own pipe.
#[cfg(windows)]
pub fn system_service_installed() -> bool {
    use windows_service::service::ServiceAccess;
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    let opened = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .and_then(|manager| manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS));
    /// `ERROR_SERVICE_DOES_NOT_EXIST`.
    const NO_SUCH_SERVICE: i32 = 1060;
    match opened {
        Ok(_) => true,
        Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(NO_SUCH_SERVICE) => {
            tracing::debug!(service = SERVICE_NAME, "system service not installed");
            false
        }
        Err(e) => {
            tracing::warn!(service = SERVICE_NAME, error = ?e, "cannot query system service, assuming it is installed");
            true
        }
    }
}

/// Protected DACL of the system log directory: SYSTEM and Administrators
/// have full control, Users may only read, so nobody else can create or
/// replace log files in it.
pub const LOG_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;BU)";

/// Creates `dir` (and its parents) unless it exists; `dir` itself gets the
/// security descriptor `sddl`, so no inherited entry lets others in.
#[cfg(windows)]
pub fn create_protected_dir(dir: &Path, sddl: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    use sshr_proto::local_ipc::SecurityDescriptor;
    use sshr_proto::win_str::to_wide;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;

    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let descriptor = SecurityDescriptor::from_sddl(sddl).with_context(|| format!("invalid SDDL {sddl}"))?;
    let attributes = descriptor.attributes();
    let path = to_wide(dir);
    // SAFETY: `path` is NUL-terminated; `attributes` points into `descriptor`, alive for the call.
    match unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&attributes)) } {
        Ok(()) => {
            tracing::info!(dir = %dir.display(), "created protected directory");
            Ok(())
        }
        Err(e) if e.code() == ERROR_ALREADY_EXISTS.to_hresult() => Ok(()),
        Err(e) => Err(e).with_context(|| format!("create {}", dir.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_under_program_files_and_program_data() {
        let dirs = SystemDirs::new(Path::new("C:/Program Files"), Path::new("C:/ProgramData"));
        assert_eq!(dirs.install, Path::new("C:/Program Files").join("SSHRemote"));
        assert_eq!(dirs.data, Path::new("C:/ProgramData").join("SSHRemote"));
        assert_eq!(dirs.log, Path::new("C:/ProgramData").join("SSHRemote").join("logs"));
    }

    #[cfg(windows)]
    #[test]
    fn current_dirs_are_absolute() {
        let dirs = SystemDirs::current().unwrap();
        assert!(dirs.install.is_absolute() && dirs.install.ends_with("SSHRemote"), "{dirs:?}");
        assert!(dirs.log.is_absolute() && dirs.log.ends_with("logs"), "{dirs:?}");
    }
}
