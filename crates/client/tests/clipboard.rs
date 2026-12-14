//! Clipboard sync between `sshr` and `sshr-host` over `--command`, each end on
//! its own private pasteboard so the system clipboard is never touched.
#![cfg(target_os = "macos")]

mod common;

use std::process::{Command, Stdio};
use std::time::Duration;

use common::{host_binary, shell_word, SSHR};
use sshr_clipboard::test_support::{noise_png, TestPasteboard};
use sshr_clipboard::{ClipboardBackend, MacPasteboard, PASTEBOARD_ENV};
use sshr_proto::test_support::{poll_until, KillOnDrop};

fn wait_for(what: &str, within: Duration, cond: impl FnMut() -> bool) -> Duration {
    poll_until(within, cond).unwrap_or_else(|| panic!("{what}: not synced within {within:?}"))
}

fn text_of(name: &str) -> Option<String> {
    MacPasteboard::named(name).read_text().unwrap()
}

fn png_of(name: &str) -> Option<Vec<u8>> {
    MacPasteboard::named(name).read_png().unwrap()
}

#[test]
fn clipboard_syncs_both_ways() {
    let host = host_binary();
    let mut host_pb = TestPasteboard::new("client-it-host");
    let mut client_pb = TestPasteboard::new("client-it-client");
    let command = format!("{PASTEBOARD_ENV}='{}' {} serve --stdio --fake-capture", host_pb.name, shell_word(&host));
    let _client = KillOnDrop(
        Command::new(SSHR)
            .args(["--headless", "--frames", "1000000", "--command", &command])
            .env(PASTEBOARD_ENV, &client_pb.name)
            .stdin(Stdio::null())
            .spawn()
            .expect("run sshr"),
    );
    let (host_name, client_name) = (host_pb.name.clone(), client_pb.name.clone());

    // Session start-up is not timed: retry the first copy until it gets through.
    wait_for("startup probe", Duration::from_secs(15), || {
        host_pb.pb.write_text("probe").unwrap();
        poll_until(Duration::from_secs(1), || text_of(&client_name).as_deref() == Some("probe")).is_some()
    });

    host_pb.pb.write_text("从被控端复制").unwrap();
    let t = wait_for("host -> client text", Duration::from_secs(1), || {
        text_of(&client_name).as_deref() == Some("从被控端复制")
    });
    eprintln!("host -> client text synced in {t:?}");

    client_pb.pb.write_text("从控制端复制").unwrap();
    let t = wait_for("client -> host text", Duration::from_secs(1), || {
        text_of(&host_name).as_deref() == Some("从控制端复制")
    });
    eprintln!("client -> host text synced in {t:?}");

    let png = noise_png(5 * 1024 * 1024, 21);
    host_pb.pb.write_png(&png).unwrap();
    let t = wait_for("host -> client png", Duration::from_secs(5), || png_of(&client_name).is_some_and(|p| p == png));
    eprintln!("host -> client {} byte PNG synced in {t:?}", png.len());

    let png = noise_png(5 * 1024 * 1024, 22);
    client_pb.pb.write_png(&png).unwrap();
    let t = wait_for("client -> host png", Duration::from_secs(5), || png_of(&host_name).is_some_and(|p| p == png));
    eprintln!("client -> host {} byte PNG synced in {t:?}", png.len());
}
