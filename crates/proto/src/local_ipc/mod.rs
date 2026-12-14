//! Local channel between processes of the same user: the host service and its
//! `bridge`, and the client and its askpass helper.
//!
//! Unix uses a socket file in a 0700 directory; Windows uses a named pipe whose
//! ACL admits only the current user. Both sides also check that the process
//! on the other end runs as the same user.
//!
//! `LocalStream` offers blocking `Read`/`Write`, and one handle may be read
//! on one thread while a clone is written on another.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;

#[cfg(unix)]
pub use unix::{host_endpoint, Canceller, LocalListener, LocalStream};
#[cfg(windows)]
pub use windows::{current_user_sid, endpoint_exists, host_endpoint, Canceller, LocalListener, LocalStream};

/// Where a listener can be reached: a socket path on Unix, a pipe name
/// (`\\.\pipe\...`) on Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint(OsString);

impl Endpoint {
    pub fn new(value: impl Into<OsString>) -> Endpoint {
        Endpoint(value.into())
    }

    /// The value of `var` when set (a socket path or pipe name, whichever this
    /// platform uses), else `default()`.
    pub fn from_env_or(var: &str, default: impl FnOnce() -> io::Result<Endpoint>) -> io::Result<Endpoint> {
        match std::env::var_os(var) {
            Some(value) if !value.is_empty() => Ok(Endpoint(value)),
            _ => default(),
        }
    }

    /// The raw value, e.g. to hand the endpoint to a child process.
    pub fn as_os_str(&self) -> &OsStr {
        &self.0
    }

    #[cfg(unix)]
    pub fn path(&self) -> &std::path::Path {
        std::path::Path::new(&self.0)
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.to_string_lossy())
    }
}

/// Prefix of every named pipe path on the local machine.
pub const PIPE_PREFIX: &str = r"\\.\pipe\";

/// Longest pipe name Windows accepts, prefix included.
pub const MAX_PIPE_NAME: usize = 256;

/// Pipe of a per-user service: `\\.\pipe\sshr-<tag>-<sid>`. The SID keeps
/// users apart and, unlike the user name, holds only ASCII letters, digits
/// and dashes.
pub fn pipe_name_for(sid: &str, tag: &str) -> String {
    format!("{PIPE_PREFIX}sshr-{tag}-{}", sanitize(sid))
}

/// One-off private pipe such as askpass's:
/// `\\.\pipe\sshr-<tag>-<sid>-<pid>-<nonce hex>`. The random nonce keeps
/// other processes from guessing the name and creating it first.
pub fn private_pipe_name(tag: &str, sid: &str, pid: u32, nonce: &[u8; 16]) -> String {
    let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{pid}-{hex}", pipe_name_for(sid, tag))
}

/// The askpass channel's pipe name.
pub fn askpass_pipe_name(sid: &str, pid: u32, nonce: &[u8; 16]) -> String {
    private_pipe_name("askpass", sid, pid, nonce)
}

/// Pipe names may not contain a backslash after the prefix; anything outside
/// the expected SID alphabet is replaced so a malformed value cannot change
/// the path.
fn sanitize(part: &str) -> String {
    part.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// Kind of error `accept` returns after its listener was cancelled.
pub const CANCELLED: io::ErrorKind = io::ErrorKind::Interrupted;

fn cancelled_error() -> io::Error {
    io::Error::new(CANCELLED, "listener cancelled")
}

fn wrong_user_error(detail: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "S-1-5-21-3623811015-3361044348-30300820-1013";

    fn assert_valid_pipe_name(name: &str) {
        let rest = name.strip_prefix(PIPE_PREFIX).expect("pipe prefix");
        assert!(name.len() <= MAX_PIPE_NAME, "{name} is too long");
        assert!(rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'), "{name}");
    }

    #[test]
    fn host_pipe_name_has_sid() {
        let name = pipe_name_for(SID, "host");
        assert_eq!(name, format!(r"\\.\pipe\sshr-host-{SID}"));
        assert_valid_pipe_name(&name);
        assert_ne!(name, pipe_name_for("S-1-5-21-1-2-3-1001", "host"));
    }

    #[test]
    fn askpass_pipe_names_differ_by_sid_pid_and_nonce() {
        let nonce = [0xab; 16];
        let name = askpass_pipe_name(SID, 4242, &nonce);
        assert_eq!(name, format!(r"\\.\pipe\sshr-askpass-{SID}-4242-{}", "ab".repeat(16)));
        assert_valid_pipe_name(&name);
        assert_ne!(name, askpass_pipe_name(SID, 4243, &nonce));
        assert_ne!(name, askpass_pipe_name("S-1-5-21-1-2-3-1001", 4242, &nonce));
        assert_ne!(name, askpass_pipe_name(SID, 4242, &[0xac; 16]));
        // The longest realistic SID (five sub-authorities of u32::MAX) still fits.
        let long_sid = format!("S-1-5-21-{}", ["4294967295"; 5].join("-"));
        assert_valid_pipe_name(&askpass_pipe_name(&long_sid, u32::MAX, &nonce));
    }

    #[test]
    fn pipe_name_cannot_escape_prefix() {
        let name = pipe_name_for(r"..\evil\x y", "host");
        assert_valid_pipe_name(&name);
    }

    #[test]
    fn endpoint_from_env_prefers_variable() {
        let var = "SSHR_LOCAL_IPC_TEST_ENDPOINT";
        std::env::remove_var(var);
        let fallback = Endpoint::from_env_or(var, || Ok(Endpoint::new("default"))).unwrap();
        assert_eq!(fallback, Endpoint::new("default"));
        std::env::set_var(var, "custom");
        let set = Endpoint::from_env_or(var, || unreachable!()).unwrap();
        std::env::remove_var(var);
        assert_eq!(set.as_os_str(), "custom");
        assert_eq!(set.to_string(), "custom");
    }
}
