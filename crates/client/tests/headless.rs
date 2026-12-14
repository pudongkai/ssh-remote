//! Runs `sshr --headless` against the host binary with its fake capture source.

mod common;

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{host_binary, shell_word, SSHR};

#[test]
fn headless_decodes_frames_from_fake_host() {
    let host = host_binary();
    let command = format!("{} serve --stdio --fake-capture", shell_word(&host));
    let start = Instant::now();
    let mut cmd = Command::new(SSHR);
    // Keep the client's clipboard sync off the system clipboard.
    #[cfg(target_os = "macos")]
    let pasteboard = sshr_clipboard::test_support::TestPasteboard::new("headless");
    #[cfg(target_os = "macos")]
    cmd.env(sshr_clipboard::PASTEBOARD_ENV, &pasteboard.name);
    // Windows: a named clipboard is in-process memory, never the system one.
    #[cfg(windows)]
    cmd.env(sshr_clipboard::PASTEBOARD_ENV, "sshr-test-headless");
    let status = cmd
        .args(["--headless", "--frames", "60", "--command", &command])
        .stdin(Stdio::null())
        .status()
        .expect("run sshr");
    assert!(status.success(), "sshr exited with {status}");
    assert!(start.elapsed() < Duration::from_secs(40));
}

/// The app ships one executable: `sshr host serve` is the host side.
#[test]
fn headless_decodes_frames_from_sshr_host_subcommand() {
    let command = format!("{} host serve --stdio --fake-capture", shell_word(Path::new(SSHR)));
    let mut cmd = Command::new(SSHR);
    #[cfg(target_os = "macos")]
    let pasteboard = sshr_clipboard::test_support::TestPasteboard::new("headless-merged");
    #[cfg(target_os = "macos")]
    cmd.env(sshr_clipboard::PASTEBOARD_ENV, &pasteboard.name);
    // Windows: a named clipboard is in-process memory, never the system one.
    #[cfg(windows)]
    cmd.env(sshr_clipboard::PASTEBOARD_ENV, "sshr-test-headless");
    let status = cmd
        .args(["--headless", "--frames", "30", "--command", &command])
        .stdin(Stdio::null())
        .status()
        .expect("run sshr");
    assert!(status.success(), "sshr exited with {status}");
}

#[test]
fn headless_fails_when_remote_is_not_sshr() {
    let status = Command::new(SSHR)
        .args(["--headless", "--frames", "1", "--command", "echo hello"])
        .stdin(Stdio::null())
        .status()
        .expect("run sshr");
    assert!(!status.success());
}
