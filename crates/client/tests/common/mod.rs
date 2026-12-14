//! Helpers shared by the client integration tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub const SSHR: &str = env!("CARGO_BIN_EXE_sshr");

/// `path` quoted as one word of a `--command` line: sh on Unix, cmd on Windows.
pub fn shell_word(path: &Path) -> String {
    if cfg!(windows) {
        format!("\"{}\"", path.display())
    } else {
        format!("'{}'", path.display())
    }
}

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
            let path = PathBuf::from(SSHR).with_file_name(format!("sshr-host{}", std::env::consts::EXE_SUFFIX));
            assert!(path.exists(), "{} not found", path.display());
            path
        })
        .clone()
}
