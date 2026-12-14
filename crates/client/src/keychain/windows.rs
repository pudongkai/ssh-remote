//! Generic credentials in Windows Credential Manager: target name
//! `SSH Remote (ssh password)/<target>`, user name `<target>`, the password
//! as UTF-8 bytes. Stored for this machine only, so a roaming profile does
//! not copy them elsewhere.

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
};

use super::SERVICE;

/// NUL-terminated UTF-16 for the API calls.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn target_name(target: &str) -> Vec<u16> {
    wide(&format!("{SERVICE}/{target}"))
}

/// The saved password for `target`, if any.
pub fn load(target: &str) -> Option<String> {
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: valid target name and out-pointer; `cred` is freed below.
    if let Err(e) = unsafe { CredReadW(PCWSTR(target_name(target).as_ptr()), CRED_TYPE_GENERIC, None, &mut cred) } {
        if e.code() != ERROR_NOT_FOUND.to_hresult() {
            tracing::warn!(target, error = %e, "cannot read saved password");
        }
        return None;
    }
    // SAFETY: CredReadW succeeded, so `cred` points to a credential whose
    // blob holds `CredentialBlobSize` bytes.
    let bytes = unsafe {
        let c = &*cred;
        let blob = if c.CredentialBlob.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
        };
        CredFree(cred.cast());
        blob
    };
    String::from_utf8(bytes).ok()
}

pub fn save(target: &str, password: &str) {
    let mut name = target_name(target);
    let mut user = wide(target);
    let mut blob = password.as_bytes().to_vec();
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.as_mut_ptr()),
        UserName: PWSTR(user.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: every pointer in `cred` refers to a buffer that outlives the call.
    if let Err(e) = unsafe { CredWriteW(&cred, 0) } {
        tracing::warn!(target, error = %e, "cannot save password to Credential Manager");
    }
}

/// Removes the saved password; nothing happens when there is none.
pub fn forget(target: &str) {
    // SAFETY: valid target name.
    let _ = unsafe { CredDeleteW(PCWSTR(target_name(target).as_ptr()), CRED_TYPE_GENERIC, None) };
}
