//! SSH passwords the user chose to remember, kept in the login keychain as
//! generic passwords with the ssh target as the account name.

use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

const SERVICE: &str = "SSH Remote (ssh password)";

/// The saved password for `target`, if any.
pub fn load(target: &str) -> Option<String> {
    let bytes = get_generic_password(SERVICE, target).ok()?;
    String::from_utf8(bytes).ok()
}

pub fn save(target: &str, password: &str) {
    if let Err(e) = set_generic_password(SERVICE, target, password.as_bytes()) {
        tracing::warn!(target, error = %e, "cannot save password to keychain");
    }
}

/// Removes the saved password; nothing happens when there is none.
pub fn forget(target: &str) {
    let _ = delete_generic_password(SERVICE, target);
}
