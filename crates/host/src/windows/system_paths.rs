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
    match opened {
        Ok(_) => true,
        Err(e) if is_missing_service(&e) => {
            tracing::debug!(service = SERVICE_NAME, "system service not installed");
            false
        }
        Err(e) => {
            tracing::warn!(service = SERVICE_NAME, error = ?e, "cannot query system service, assuming it is installed");
            true
        }
    }
}

/// Whether `e` says the service does not exist (`ERROR_SERVICE_DOES_NOT_EXIST`).
#[cfg(windows)]
pub fn is_missing_service(e: &windows_service::Error) -> bool {
    const NO_SUCH_SERVICE: i32 = 1060;
    matches!(e, windows_service::Error::Winapi(e) if e.raw_os_error() == Some(NO_SUCH_SERVICE))
}

/// Security of the system data and log directories: owned by
/// Administrators, with a protected DACL in which SYSTEM and Administrators
/// have full control and Users may only read, so nobody else can create,
/// replace or link entries in them. Files and folders created inside inherit it.
pub const SYSTEM_DIR_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;BU)";

/// How often a directory that keeps being replaced is removed and created
/// again before giving up.
#[cfg_attr(not(windows), allow(dead_code))]
const PROTECT_ATTEMPTS: usize = 3;

/// Prepares the data and log directories, run by an elevated administrator
/// or by SYSTEM. `%ProgramData%` lets every user create folders, so either
/// directory being a link, not a directory, unreadable or owned by anyone but
/// SYSTEM or Administrators means someone else made it: it is removed
/// without following links and created again. Each one then gets
/// `SYSTEM_DIR_SDDL`, set through a handle to the checked directory.
#[cfg(windows)]
pub fn prepare_system_dirs(dirs: &SystemDirs) -> anyhow::Result<()> {
    protect_dir(&dirs.data)?;
    protect_dir(&dirs.log)
}

/// A directory found at a path, opened without following links.
#[cfg(windows)]
enum Found {
    Missing,
    Trusted(std::os::windows::io::OwnedHandle),
    Untrusted(String),
}

/// Makes `dir`, whose parent must exist, a trusted directory with `SYSTEM_DIR_SDDL`.
#[cfg(windows)]
fn protect_dir(dir: &Path) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::os::windows::io::AsHandle;
    use sshr_proto::local_ipc::SecurityDescriptor;

    let descriptor = SecurityDescriptor::from_sddl(SYSTEM_DIR_SDDL).context("invalid SYSTEM_DIR_SDDL")?;
    for _ in 0..PROTECT_ATTEMPTS {
        match open_dir(dir)? {
            Found::Missing => create_dir(dir, &descriptor)?,
            Found::Untrusted(reason) => {
                tracing::warn!(dir = %dir.display(), reason, "directory not created by an administrator, removing it");
                remove_untrusted(dir)?;
            }
            Found::Trusted(handle) => {
                descriptor
                    .apply(handle.as_handle())
                    .with_context(|| format!("set the permissions of {}", dir.display()))?;
                tracing::info!(dir = %dir.display(), "directory ready with protected permissions");
                return Ok(());
            }
        }
    }
    anyhow::bail!("{} keeps being replaced by someone else", dir.display())
}

/// Opens `dir` itself, also when it is a link, with the rights to read its
/// owner and replace its owner and DACL, and tells whether it can be trusted.
#[cfg(windows)]
fn open_dir(dir: &Path) -> anyhow::Result<Found> {
    use anyhow::Context;
    use sshr_proto::win_str::to_wide;
    use std::os::windows::io::FromRawHandle;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    };

    let path = to_wide(dir);
    let access = READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_ATTRIBUTES;
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    // Backup semantics opens a directory; open-reparse-point opens a link
    // or junction itself instead of its target.
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    // SAFETY: `path` is NUL-terminated and outlives the call.
    let opened = unsafe { CreateFileW(PCWSTR(path.as_ptr()), access.0, share, None, OPEN_EXISTING, flags, None) };
    let handle = match opened {
        Ok(handle) => handle,
        Err(e) if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].iter().any(|c| e.code() == c.to_hresult()) => {
            return Ok(Found::Missing)
        }
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => return Ok(Found::Untrusted(format!("cannot open it: {e}"))),
        Err(e) => return Err(e).with_context(|| format!("open {}", dir.display())),
    };
    // SAFETY: a fresh handle nothing else owns.
    let handle = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle.0) };
    check_opened_dir(handle).with_context(|| format!("inspect {}", dir.display()))
}

/// Whether the opened entry is a real directory owned by SYSTEM or Administrators.
#[cfg(windows)]
fn check_opened_dir(handle: std::os::windows::io::OwnedHandle) -> anyhow::Result<Found> {
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use sshr_proto::local_ipc::ObjectOwner;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::Authorization::SE_FILE_OBJECT;
    use windows::Win32::Security::{WinBuiltinAdministratorsSid, WinLocalSystemSid};
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: valid handle and out-pointer.
    unsafe { GetFileInformationByHandle(HANDLE(handle.as_raw_handle()), &mut info) }?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Ok(Found::Untrusted("it is a link or junction".into()));
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return Ok(Found::Untrusted("it is not a directory".into()));
    }
    let owner = ObjectOwner::of_handle(handle.as_handle(), SE_FILE_OBJECT)?;
    if owner.is_any(&[WinLocalSystemSid, WinBuiltinAdministratorsSid]) {
        return Ok(Found::Trusted(handle));
    }
    Ok(Found::Untrusted(format!("it is owned by {}", owner.sid_string())))
}

/// Creates `dir` with `descriptor`; one created meanwhile by someone else
/// is left for the next check.
#[cfg(windows)]
fn create_dir(dir: &Path, descriptor: &sshr_proto::local_ipc::SecurityDescriptor) -> anyhow::Result<()> {
    use anyhow::Context;
    use sshr_proto::win_str::to_wide;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;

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

/// Removes `path` without following it when it is a link or junction.
#[cfg(windows)]
fn remove_untrusted(path: &Path) -> anyhow::Result<()> {
    use anyhow::Context;
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other.with_context(|| format!("inspect {}", path.display()))?,
    };
    let removed = if meta.file_type().is_symlink() {
        std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path))
    } else if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    removed.with_context(|| format!("remove {}", path.display()))?;
    tracing::info!(path = %path.display(), "removed untrusted entry");
    Ok(())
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

    #[test]
    fn system_dirs_belong_to_administrators_and_only_admit_reading() {
        assert!(SYSTEM_DIR_SDDL.starts_with("O:BAD:P("), "{SYSTEM_DIR_SDDL}");
        for ace in ["(A;OICI;FA;;;SY)", "(A;OICI;FA;;;BA)", "(A;OICI;FR;;;BU)"] {
            assert!(SYSTEM_DIR_SDDL.contains(ace), "{ace}");
        }
        assert_eq!(SYSTEM_DIR_SDDL.matches("(A;").count(), 3);
    }

    #[cfg(windows)]
    #[test]
    fn current_dirs_are_absolute() {
        let dirs = SystemDirs::current().unwrap();
        assert!(dirs.install.is_absolute() && dirs.install.ends_with("SSHRemote"), "{dirs:?}");
        assert!(dirs.log.is_absolute() && dirs.log.ends_with("logs"), "{dirs:?}");
    }
}
