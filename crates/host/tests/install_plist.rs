//! The LaunchAgent plist written by `sshr-host install` is accepted by plutil.

#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::Command;

use sshr_host::install::render_plist;

#[test]
fn rendered_plist_is_valid_and_points_at_exe() {
    let dir = tempfile::tempdir().unwrap();
    let exe = Path::new("/Applications/A & <B>.app/Contents/MacOS/sshr-host");
    let plist = dir.path().join("agent.plist");
    std::fs::write(&plist, render_plist(exe, &["serve"], Path::new("/Users/x/Library/Logs"))).unwrap();
    let lint = Command::new("plutil").arg("-lint").arg(&plist).output().unwrap();
    assert!(lint.status.success(), "{}", String::from_utf8_lossy(&lint.stdout));
    let json = Command::new("plutil").args(["-convert", "json", "-o", "-"]).arg(&plist).output().unwrap();
    let json = String::from_utf8(json.stdout).unwrap();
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
