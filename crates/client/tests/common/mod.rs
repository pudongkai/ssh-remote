//! Helpers shared by the client integration tests.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

pub const SSHR: &str = env!("CARGO_BIN_EXE_sshr");

/// `sshr-host` from the same target directory. Built once per test binary so
/// tests never run against a stale host left over from an earlier build.
pub fn host_binary() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let status = Command::new(env!("CARGO"))
                .args(["build", "-p", "sshr-host"])
                .status()
                .expect("run cargo build -p sshr-host");
            assert!(status.success(), "cargo build -p sshr-host failed");
            let path = PathBuf::from(SSHR).with_file_name("sshr-host");
            assert!(path.exists(), "{} not found", path.display());
            path
        })
        .clone()
}
