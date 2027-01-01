//! Conversions between Rust strings and the NUL-terminated UTF-16 strings
//! Win32 APIs take and return.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

/// `s` as UTF-16 with a terminating NUL, for `PCWSTR` arguments.
pub fn to_wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// The text of `buf` up to its first NUL (all of it when there is none);
/// invalid UTF-16 becomes U+FFFD.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_nul_terminated_utf16() {
        let wide = to_wide("SSHRemote 被控");
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(from_wide(&wide), "SSHRemote 被控");
        assert_eq!(from_wide(&[0x41, 0x42]), "AB");
        assert_eq!(from_wide(&[0x41, 0, 0x42]), "A");
    }
}
