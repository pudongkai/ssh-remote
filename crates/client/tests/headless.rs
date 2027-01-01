//! Runs `sshr --headless` against the host binary with its fake capture source.

mod common;

use std::fs::File;
use std::io::{self, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use openh264::encoder::Encoder;
use openh264::formats::YUVBuffer;
use sshr_proto::{
    write_frame, write_magic, DisplayInfo, FrameReader, HelloAck, Message, Os, Permissions, VideoFrame, PROTO_VERSION,
};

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

/// Set for the process that plays the host: the version it reports and the
/// file that receives every message the client sent.
const FAKE_HOST_VERSION: &str = "SSHR_TEST_FAKE_HOST_VERSION";
const FAKE_HOST_LOG: &str = "SSHR_TEST_FAKE_HOST_LOG";
const FAKE_HOST_FRAMES: u64 = 20;

/// Not a test: the host side of `messages_to_host`, started by `sshr` through
/// its `--command`. Does nothing without the variables above.
#[test]
#[ignore = "helper process of other tests"]
fn fake_host() {
    let (Ok(version), Some(log)) = (std::env::var(FAKE_HOST_VERSION), std::env::var_os(FAKE_HOST_LOG)) else {
        return;
    };
    let mut log = File::create(log).unwrap();
    let mut input = FrameReader::new(io::stdin());
    let mut output = io::stdout();
    write_magic(&mut output).unwrap();
    assert!(matches!(input.read_message().unwrap(), Some(Message::Hello(_))));
    let ack = HelloAck {
        proto_version: PROTO_VERSION,
        displays: vec![DisplayInfo { id: 1, width_pt: 64, height_pt: 64, scale: 1.0 }],
        permissions: Permissions { screen: true, accessibility: true },
        host_os: Os::current(),
        host_version: version,
    };
    write_frame(&mut output, &Message::HelloAck(ack)).unwrap();
    let mut encoder = Encoder::new().unwrap();
    for seq in 0..FAKE_HOST_FRAMES {
        let data = encoder.encode(&YUVBuffer::new(64, 64)).unwrap().to_vec();
        let frame = VideoFrame { seq, capture_ts_us: 0, keyframe: seq == 0, width: 64, height: 64, data };
        write_frame(&mut output, &Message::VideoFrame(frame)).unwrap();
        output.flush().unwrap();
        // Slow enough for the decoder to take every frame.
        std::thread::sleep(Duration::from_millis(20));
    }
    while let Some(msg) = input.read_message().unwrap() {
        write_frame(&mut log, &msg).unwrap();
    }
    // Skips the test runner's own output after the protocol stream.
    std::process::exit(0);
}

/// Runs the client against `fake_host` and returns what it sent after `Hello`.
fn messages_to_host(version: &str) -> Vec<Message> {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("messages");
    let this = std::env::current_exe().unwrap();
    let command = format!("{} --exact fake_host --ignored --nocapture", shell_word(&this));
    let mut cmd = Command::new(SSHR);
    #[cfg(target_os = "macos")]
    let pasteboard = sshr_clipboard::test_support::TestPasteboard::new(&format!("headless-{version}"));
    #[cfg(target_os = "macos")]
    cmd.env(sshr_clipboard::PASTEBOARD_ENV, &pasteboard.name);
    #[cfg(windows)]
    cmd.env(sshr_clipboard::PASTEBOARD_ENV, "sshr-test-headless");
    let status = cmd
        .env(FAKE_HOST_VERSION, version)
        .env(FAKE_HOST_LOG, &log)
        .args(["--headless", "--frames", &FAKE_HOST_FRAMES.to_string(), "--command", &command])
        .stdin(Stdio::null())
        .status()
        .expect("run sshr");
    assert!(status.success(), "sshr exited with {status}");
    let mut sent = FrameReader::new(BufReader::new(File::open(&log).unwrap()));
    std::iter::from_fn(|| sent.read_message().unwrap()).collect()
}

#[test]
fn frames_are_confirmed_to_a_host_that_supports_it() {
    let sent = messages_to_host(&HelloAck::tagged_version("9.9.9"));
    assert_eq!(sent.first(), Some(&Message::VideoAck { next_seq: 0 }));
    let acks: Vec<_> = sent.into_iter().filter(|m| matches!(m, Message::VideoAck { .. })).collect();
    let expected: Vec<_> = (0..=FAKE_HOST_FRAMES).map(|next_seq| Message::VideoAck { next_seq }).collect();
    assert_eq!(acks, expected);
}

#[test]
fn nothing_is_confirmed_to_an_older_host() {
    let sent = messages_to_host("9.9.9");
    assert!(sent.iter().any(|m| matches!(m, Message::Ping { .. })), "{sent:?}");
    assert!(!sent.iter().any(|m| matches!(m, Message::VideoAck { .. })), "{sent:?}");
}
