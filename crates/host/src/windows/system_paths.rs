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

/// Prepares the log directory for the service, run by an administrator.
/// `%ProgramData%` lets every user create folders, so a data or log directory
/// that is a link or not owned by SYSTEM or Administrators was made by
/// someone else and is removed with its contents; the log directory then
/// gets `LOG_DIR_SDDL` again, also when it already existed.
#[cfg(windows)]
pub fn prepare_log_dir(dirs: &SystemDirs) -> anyhow::Result<()> {
    for dir in [&dirs.data, &dirs.log] {
        if !trusted_dir(dir)? {
            tracing::warn!(dir = %dir.display(), "directory not created by an administrator, removing it");
            remove_untrusted(dir)?;
            break;
        }
    }
    create_protected_dir(&dirs.log, LOG_DIR_SDDL)?;
    reset_dacl(&dirs.log, LOG_DIR_SDDL)
}

/// Whether `dir` is missing, or a real directory owned by SYSTEM or Administrators.
#[cfg(windows)]
fn trusted_dir(dir: &Path) -> anyhow::Result<bool> {
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(anyhow::Error::new(e).context(format!("inspect {}", dir.display()))),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => Ok(false),
        Ok(_) => owned_by_system_or_admins(dir),
    }
}

/// Removes `path` without following it when it is a link or junction.
#[cfg(windows)]
fn remove_untrusted(path: &Path) -> anyhow::Result<()> {
    use anyhow::Context;
    let meta = std::fs::symlink_metadata(path).with_context(|| format!("inspect {}", path.display()))?;
    let removed = if meta.file_type().is_symlink() {
        std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path))
    } else if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    removed.with_context(|| format!("remove {}", path.display()))
}

#[cfg(windows)]
fn owned_by_system_or_admins(path: &Path) -> anyhow::Result<bool> {
    use anyhow::Context;
    use sshr_proto::win_str::to_wide;
    use windows::core::{BOOL, PCWSTR};
    use windows::Win32::Security::{
        GetFileSecurityW, GetSecurityDescriptorOwner, IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalSystemSid,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    };

    let name = to_wide(path);
    let mut needed = 0u32;
    // SAFETY: a size query without a buffer; `name` is NUL-terminated.
    let _ = unsafe { GetFileSecurityW(PCWSTR(name.as_ptr()), OWNER_SECURITY_INFORMATION.0, None, 0, &mut needed) };
    if needed == 0 {
        anyhow::bail!("cannot read the owner of {}: {}", path.display(), std::io::Error::last_os_error());
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    let sd = PSECURITY_DESCRIPTOR(buf.as_mut_ptr().cast());
    // SAFETY: `buf` holds `needed` bytes, aligned for a security descriptor.
    unsafe { GetFileSecurityW(PCWSTR(name.as_ptr()), OWNER_SECURITY_INFORMATION.0, Some(sd), needed, &mut needed) }
        .ok()
        .with_context(|| format!("read the owner of {}", path.display()))?;
    let mut owner = PSID::default();
    let mut defaulted = BOOL::default();
    // SAFETY: `sd` is the descriptor read above; `owner` points into `buf`.
    unsafe { GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted) }.context("GetSecurityDescriptorOwner")?;
    // SAFETY: `owner` is a valid SID while `buf` lives.
    let trusted = unsafe { IsWellKnownSid(owner, WinLocalSystemSid).as_bool() || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool() };
    Ok(trusted)
}

/// Replaces the DACL of `path` with the protected DACL of `sddl`.
#[cfg(windows)]
fn reset_dacl(path: &Path, sddl: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    use sshr_proto::local_ipc::SecurityDescriptor;
    use sshr_proto::win_str::to_wide;
    use windows::core::PCWSTR;
    use windows::Win32::Security::{SetFileSecurityW, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    let descriptor = SecurityDescriptor::from_sddl(sddl).with_context(|| format!("invalid SDDL {sddl}"))?;
    let sd = PSECURITY_DESCRIPTOR(descriptor.attributes().lpSecurityDescriptor);
    let name = to_wide(path);
    // The descriptor's DACL is marked protected (`D:P`), so inherited entries are dropped.
    // SAFETY: `name` is NUL-terminated; `sd` points into `descriptor`, alive for the call.
    unsafe { SetFileSecurityW(PCWSTR(name.as_ptr()), DACL_SECURITY_INFORMATION, sd) }
        .ok()
        .with_context(|| format!("set the permissions of {}", path.display()))?;
    tracing::info!(dir = %path.display(), "reset directory permissions");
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

    #[cfg(windows)]
    #[test]
    fn current_dirs_are_absolute() {
        let dirs = SystemDirs::current().unwrap();
        assert!(dirs.install.is_absolute() && dirs.install.ends_with("SSHRemote"), "{dirs:?}");
        assert!(dirs.log.is_absolute() && dirs.log.ends_with("logs"), "{dirs:?}");
    }
}
