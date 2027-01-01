//! The LaunchAgent plists written by `sshr-host install` are accepted by plutil.

#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::Command;

use sshr_host::install::{render_plist, sessiond, LABEL};

/// Checks `plist` with plutil and returns it as JSON.
fn lint_to_json(plist: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.plist");
    std::fs::write(&path, plist).unwrap();
    let lint = Command::new("plutil").arg("-lint").arg(&path).output().unwrap();
    assert!(lint.status.success(), "{}", String::from_utf8_lossy(&lint.stdout));
    let json = Command::new("plutil").args(["-convert", "json", "-o", "-"]).arg(&path).output().unwrap();
    String::from_utf8(json.stdout).unwrap()
}

#[test]
fn rendered_plist_is_valid_and_points_at_exe() {
    let exe = Path::new("/Applications/A & <B>.app/Contents/MacOS/sshr-host");
    let json = lint_to_json(&render_plist(LABEL, exe, &["serve"], Path::new("/Users/x/Library/Logs")));
    for expected in [
        r#""Label":"com.sshr.host""#,
        r#""ProgramArguments":["\/Applications\/A & <B>.app\/Contents\/MacOS\/sshr-host","serve"]"#,
        r#""StandardErrorPath":"\/Users\/x\/Library\/Logs\/sshr-host.launchd.log""#,
        r#""LimitLoadToSessionType":"Aqua""#,
        r#""RunAtLoad":true"#,
        r#""KeepAlive":true"#,
    ] {
        assert!(json.contains(expected), "missing {expected} in {json}");
    }
}

#[test]
fn session_service_starts_at_login() {
    let exe = Path::new("/Applications/SSHRemote.app/Contents/MacOS/sshr");
    let json = lint_to_json(&sessiond::plist(exe, &["host"], Path::new("/Users/x/Library/Logs")));
    for expected in [
        r#""Label":"com.sshr.sessiond""#,
        r#""ProgramArguments":["\/Applications\/SSHRemote.app\/Contents\/MacOS\/sshr","host","sessiond"]"#,
        r#""StandardErrorPath":"\/Users\/x\/Library\/Logs\/sshr-sessiond.launchd.log""#,
        r#""RunAtLoad":true"#,
        r#""KeepAlive":true"#,
    ] {
        assert!(json.contains(expected), "missing {expected} in {json}");
    }
    let path = sessiond::plist_path(Path::new("/Users/x"));
    assert_eq!(path, Path::new("/Users/x/Library/LaunchAgents/com.sshr.sessiond.plist"));
}
