//! End-to-end checks against the real binary with the fake capture source.

use std::ffi::{OsStr, OsString};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use sshr_proto::test_support::{poll_until, KillOnDrop};
use sshr_proto::{write_frame, FrameReader, Hello, Message, Os, Quality, VideoFrame, PROTO_VERSION};

const BIN: &str = env!("CARGO_BIN_EXE_sshr-host");

/// A spawned process speaking the protocol on its stdio, as the client would.
struct Peer {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: FrameReader<ChildStdout>,
}

impl Peer {
    fn spawn(args: &[&str], envs: &[(&str, &OsStr)]) -> Peer {
        let mut cmd = Command::new(BIN);
        cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        cmd.envs(envs.iter().copied());
        let mut child = cmd.spawn().expect("spawn sshr-host");
        let stdin = child.stdin.take();
        let reader = FrameReader::new(child.stdout.take().unwrap());
        Peer { child, stdin, reader }
    }

    fn send(&mut self, msg: &Message) {
        use std::io::Write;
        let stdin = self.stdin.as_mut().unwrap();
        write_frame(stdin, msg).unwrap();
        stdin.flush().unwrap();
    }

    /// Sends one message given as its encoded bytes.
    fn send_body(&mut self, body: &[u8]) {
        use std::io::Write;
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(&(body.len() as u32).to_be_bytes()).unwrap();
        stdin.write_all(body).unwrap();
        stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Option<Message> {
        self.reader.read_message().unwrap()
    }

    /// Reads the magic, sends `hello` and returns the reply.
    fn handshake(&mut self, hello: Hello) -> Message {
        assert_eq!(self.reader.find_magic().unwrap(), 0, "no bytes may precede the magic");
        self.send(&Message::Hello(hello));
        self.recv().expect("reply to Hello")
    }

    fn wait_exit(mut self, within: Duration) {
        drop(self.stdin.take());
        if poll_until(within, || self.child.try_wait().unwrap().is_some()).is_none() {
            let _ = self.child.kill();
            panic!("process did not exit in {within:?}");
        }
    }
}

fn expect_ack(msg: Message) {
    match msg {
        Message::HelloAck(ack) => {
            assert_eq!(ack.proto_version, PROTO_VERSION);
            assert_eq!(ack.displays.len(), 1);
            assert_eq!(ack.host_os, Os::current());
            assert_eq!(ack.host_version, format!("{}+video-ack", env!("CARGO_PKG_VERSION")));
            assert!(ack.supports_video_ack());
        }
        other => panic!("expected HelloAck, got {other:?}"),
    }
}

#[test]
fn stdio_streams_video() {
    let mut peer = Peer::spawn(&["serve", "--stdio", "--fake-capture"], &[]);
    expect_ack(peer.handshake(Hello::new(0, Quality::High, 30)));
    let start = Instant::now();
    let mut frames = 0u64;
    let mut last_ping = start;
    while start.elapsed() < Duration::from_secs(10) {
        match peer.recv().expect("stream ended early") {
            Message::VideoFrame(v) => {
                assert_eq!(v.seq, frames);
                if frames == 0 {
                    assert!(v.keyframe, "first frame must be a keyframe");
                    assert_eq!((v.width, v.height), (1280, 720));
                }
                frames += 1;
            }
            Message::Pong { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
        if last_ping.elapsed() >= Duration::from_secs(2) {
            peer.send(&Message::Ping { ts_us: 1 });
            last_ping = Instant::now();
        }
    }
    eprintln!("{frames} frames in 10 s");
    assert!(frames >= 200, "only {frames} frames in 10 s");
    peer.send(&Message::Bye { message: "done".into() });
    peer.wait_exit(Duration::from_secs(10));
}

#[test]
fn version_mismatch_gets_error() {
    for version in [PROTO_VERSION - 1, PROTO_VERSION + 1] {
        let mut peer = Peer::spawn(&["serve", "--stdio", "--fake-capture"], &[]);
        let hello = Hello { proto_version: version, ..Hello::new(0, Quality::High, 30) };
        match peer.handshake(hello) {
            Message::Error { message } => assert!(message.contains("upgrade both sides"), "{message}"),
            other => panic!("version {version}: expected Error, got {other:?}"),
        }
        assert_eq!(peer.recv(), None);
        peer.wait_exit(Duration::from_secs(10));
    }
}

/// An old client whose `Hello` lacks `client_os` still gets the mismatch error.
#[test]
fn version_2_hello_gets_error() {
    let mut peer = Peer::spawn(&["serve", "--stdio", "--fake-capture"], &[]);
    assert_eq!(peer.reader.find_magic().unwrap(), 0);
    // postcard of the v2 `Message::Hello`: variant 0, proto_version 2, display 0,
    // quality High (variant 1), fps 30.
    peer.send_body(&[0, 2, 0, 1, 30]);
    match peer.recv() {
        Some(Message::Error { message }) => assert!(message.contains("upgrade both sides"), "{message}"),
        other => panic!("expected Error, got {other:?}"),
    }
    assert_eq!(peer.recv(), None);
    peer.wait_exit(Duration::from_secs(10));
}

/// Receives `count` frames in order, passing each to `on_frame`, and expects
/// nothing else but pings, which are answered, and pongs. Returns the number of both.
fn recv_frames(peer: &mut Peer, count: u64, mut on_frame: impl FnMut(&mut Peer, VideoFrame)) -> (usize, usize) {
    let (mut next, mut pings, mut pongs) = (0, 0, 0);
    while next < count {
        match peer.recv().expect("stream ended early") {
            Message::VideoFrame(frame) => {
                assert_eq!(frame.seq, next);
                next += 1;
                on_frame(peer, frame);
            }
            Message::Ping { ts_us } => {
                pings += 1;
                peer.send(&Message::Pong { ts_us });
            }
            Message::Pong { .. } => pongs += 1,
            other => panic!("unexpected {other:?}"),
        }
    }
    (pings, pongs)
}

#[test]
fn client_that_confirms_frames_gets_video() {
    let mut peer = Peer::spawn(&["serve", "--stdio", "--fake-capture"], &[]);
    expect_ack(peer.handshake(Hello::new(0, Quality::High, 30)));
    peer.send(&Message::VideoAck { next_seq: 0 });
    let (pings, _) = recv_frames(&mut peer, 30, |peer, frame| peer.send(&frame.ack()));
    assert!(pings > 0, "the host measures the round trip");
    peer.send(&Message::Bye { message: "done".into() });
    peer.wait_exit(Duration::from_secs(10));
}

/// TC-6: confirmations that repeat, go back or are for frames never sent.
#[test]
fn odd_confirmations_do_not_stop_video() {
    let mut peer = Peer::spawn(&["serve", "--stdio", "--fake-capture"], &[]);
    expect_ack(peer.handshake(Hello::new(0, Quality::High, 30)));
    for next_seq in [0, 0, 5_000, u64::MAX] {
        peer.send(&Message::VideoAck { next_seq });
    }
    recv_frames(&mut peer, 60, |peer, frame| {
        let seq = frame.seq;
        for next_seq in [seq.saturating_sub(3), seq + 1_000, u64::MAX, seq + 1, seq + 1, 0] {
            peer.send(&Message::VideoAck { next_seq });
        }
    });
    peer.send(&Message::Bye { message: "done".into() });
    peer.wait_exit(Duration::from_secs(10));
}

/// A client without `VideoAck`: its messages are the bytes commit 74e3eab sends.
#[test]
fn old_client_gets_video() {
    let mut peer = Peer::spawn(&["serve", "--stdio", "--fake-capture"], &[]);
    assert_eq!(peer.reader.find_magic().unwrap(), 0);
    // Hello: variant 0, proto_version 3, display 0, quality High, fps 30, client_os MacOs.
    peer.send_body(&[0, 3, 0, 1, 30, 0]);
    expect_ack(peer.recv().expect("reply to Hello"));
    // Ping: variant 11, ts_us 5.
    peer.send_body(&[11, 5]);
    let counts = recv_frames(&mut peer, 30, |_, _| {});
    assert_eq!(counts, (0, 1), "(pings, pongs)");
    // Bye: variant 14, message "done".
    peer.send_body(&[14, 4, b'd', b'o', b'n', b'e']);
    peer.wait_exit(Duration::from_secs(10));
}

/// A fresh endpoint for one test server: a socket in a temp dir, or a pipe
/// with a unique name.
#[cfg(unix)]
fn test_endpoint(dir: &std::path::Path) -> OsString {
    dir.join("sshr/host.sock").into()
}

#[cfg(windows)]
fn test_endpoint(_dir: &std::path::Path) -> OsString {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!(r"\\.\pipe\sshr-e2e-{}-{nanos}", std::process::id()).into()
}

/// Waits for the socket file and checks it is srw------- in a 0700 directory.
#[cfg(unix)]
fn wait_for_server(endpoint: &OsStr) {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let sock = std::path::Path::new(endpoint);
    assert!(poll_until(Duration::from_secs(10), || sock.exists()).is_some(), "socket never appeared");
    let meta = std::fs::metadata(sock).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600, "socket must be srw-------");
    assert_eq!(std::fs::metadata(sock.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
}

/// Waits until the pipe accepts a connection. The probe connection closes
/// without a handshake, so it never replaces a session.
#[cfg(windows)]
fn wait_for_server(endpoint: &OsStr) {
    use sshr_proto::local_ipc::{Endpoint, LocalStream};
    let ep = Endpoint::new(endpoint);
    let up = poll_until(Duration::from_secs(10), || LocalStream::connect(&ep).is_ok());
    assert!(up.is_some(), "pipe never appeared");
}

#[test]
fn socket_bridge_handshake_and_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let sock = test_endpoint(dir.path());
    let _server = KillOnDrop(
        Command::new(BIN)
            .args(["serve", "--fake-capture", "--log-stderr"])
            .env("SSHR_SOCKET", &sock)
            .spawn()
            .unwrap(),
    );
    wait_for_server(&sock);

    let mut first = Peer::spawn(&["bridge"], &[("SSHR_SOCKET", sock.as_os_str())]);
    expect_ack(first.handshake(Hello::new(0, Quality::Standard, 30)));
    assert!(matches!(first.recv(), Some(Message::VideoFrame(v)) if v.keyframe && v.width == 1280));

    // A second client takes over; the first gets Bye and then EOF.
    let mut second = Peer::spawn(&["bridge"], &[("SSHR_SOCKET", sock.as_os_str())]);
    expect_ack(second.handshake(Hello::new(0, Quality::High, 30)));
    let mut saw_bye = false;
    while let Some(msg) = first.recv() {
        saw_bye |= matches!(msg, Message::Bye { .. });
    }
    assert!(saw_bye, "replaced session must receive Bye");
    first.wait_exit(Duration::from_secs(10));
    assert!(matches!(second.recv(), Some(Message::VideoFrame(v)) if v.keyframe));
    second.send(&Message::Bye { message: "done".into() });
    second.wait_exit(Duration::from_secs(10));
}

/// TC-7: a client that announces confirmations and then never sends any.
#[test]
fn client_that_stops_confirming_is_still_served_and_can_leave() {
    let dir = tempfile::tempdir().unwrap();
    let sock = test_endpoint(dir.path());
    let _server = KillOnDrop(
        Command::new(BIN).args(["serve", "--fake-capture", "--log-stderr"]).env("SSHR_SOCKET", &sock).spawn().unwrap(),
    );
    wait_for_server(&sock);

    let mut silent = Peer::spawn(&["bridge"], &[("SSHR_SOCKET", sock.as_os_str())]);
    expect_ack(silent.handshake(Hello::new(0, Quality::High, 30)));
    silent.send(&Message::VideoAck { next_seq: 0 });
    let mut frames = 0;
    for ts_us in 0..25 {
        silent.send(&Message::Ping { ts_us });
        let asked = Instant::now();
        loop {
            match silent.recv().expect("stream ended early") {
                Message::Pong { ts_us: answered } if answered == ts_us => break,
                Message::VideoFrame(_) => frames += 1,
                Message::Ping { .. } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(asked.elapsed() < Duration::from_millis(500), "ping answered after {:?}", asked.elapsed());
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(frames, 1, "nothing may follow the unconfirmed frame");
    let left = Instant::now();
    silent.send(&Message::Bye { message: "done".into() });
    while silent.recv().is_some() {}
    assert!(left.elapsed() < Duration::from_secs(1), "session ended after {:?}", left.elapsed());

    let mut next = Peer::spawn(&["bridge"], &[("SSHR_SOCKET", sock.as_os_str())]);
    expect_ack(next.handshake(Hello::new(0, Quality::High, 30)));
    next.send(&Message::VideoAck { next_seq: 0 });
    recv_frames(&mut next, 30, |peer, frame| peer.send(&frame.ack()));
    next.send(&Message::Bye { message: "done".into() });
    next.wait_exit(Duration::from_secs(10));
}

#[cfg(target_os = "macos")]
mod clipboard {
    use sshr_clipboard::test_support::{noise_png, TestPasteboard};
    use sshr_clipboard::{ClipboardBackend, MacPasteboard, PASTEBOARD_ENV};
    use sshr_proto::{split_clipboard, ClipboardAssembler, ClipboardData, ClipboardKind};

    use super::*;

    /// Longest allowed pause between video frames while a clipboard transfer is in flight.
    const MAX_FRAME_GAP: Duration = Duration::from_millis(500);

    /// Reads until one clipboard payload is complete and one more frame
    /// arrives. Returns the payload and the longest gap between video frames
    /// from the last frame before the transfer to the first one after it.
    fn recv_clipboard(peer: &mut Peer, within: Duration) -> (ClipboardData, Duration) {
        let deadline = Instant::now() + within;
        let mut asm = ClipboardAssembler::new();
        let (mut last_frame, mut started, mut max_gap) = (Instant::now(), false, Duration::ZERO);
        let mut done = None;
        loop {
            assert!(Instant::now() < deadline, "no clipboard payload within {within:?}");
            match peer.recv().expect("stream ended early") {
                Message::VideoFrame(_) => {
                    if started {
                        max_gap = max_gap.max(last_frame.elapsed());
                    }
                    last_frame = Instant::now();
                    if let Some(data) = done.take() {
                        return (data, max_gap);
                    }
                }
                Message::ClipboardChunk(chunk) => {
                    started = true;
                    done = asm.push(chunk).unwrap().or(done);
                }
                _ => {}
            }
        }
    }

    /// Sends `data` as clipboard chunks, then reads the stream until `applied`
    /// holds. Fails if the host sends any clipboard chunk back meanwhile.
    fn send_clipboard(peer: &mut Peer, kind: ClipboardKind, data: &[u8], within: Duration, applied: impl Fn() -> bool) {
        for chunk in split_clipboard(1, kind, data).unwrap() {
            peer.send(&Message::ClipboardChunk(chunk));
        }
        let deadline = Instant::now() + within;
        // Keep reading a while after the write lands, to catch an echo.
        let mut echo_check_until = None;
        while echo_check_until.is_none_or(|t| Instant::now() < t) {
            assert!(Instant::now() < deadline || echo_check_until.is_some(), "host clipboard not updated within {within:?}");
            match peer.recv().expect("stream ended early") {
                Message::ClipboardChunk(c) => panic!("host echoed clipboard back: {c:?}"),
                _ if echo_check_until.is_none() && applied() => {
                    echo_check_until = Some(Instant::now() + sshr_clipboard::POLL_INTERVAL * 3);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn stdio_clipboard_sync_keeps_video_flowing() {
        let mut host = TestPasteboard::new("e2e-host");
        let mut peer = Peer::spawn(&["serve", "--stdio", "--fake-capture"], &[(PASTEBOARD_ENV, OsStr::new(&host.name))]);
        expect_ack(peer.handshake(Hello::new(0, Quality::Standard, 30)));
        for _ in 0..3 {
            assert!(matches!(peer.recv(), Some(Message::VideoFrame(_))));
        }

        host.pb.write_text("host 文本").unwrap();
        let (data, _) = recv_clipboard(&mut peer, Duration::from_secs(1));
        assert_eq!((data.kind, data.data.as_slice()), (ClipboardKind::Text, "host 文本".as_bytes()));

        let png = noise_png(5 * 1024 * 1024, 11);
        host.pb.write_png(&png).unwrap();
        let (data, gap) = recv_clipboard(&mut peer, Duration::from_secs(10));
        assert_eq!(data.kind, ClipboardKind::Png);
        assert!(data.data == png, "PNG differs after transfer");
        eprintln!("longest video gap during PNG transfer: {gap:?}");
        assert!(gap <= MAX_FRAME_GAP, "video paused for {gap:?} during the PNG transfer");

        let host_pb = || MacPasteboard::named(&host.name);
        let text = "client 文本";
        send_clipboard(&mut peer, ClipboardKind::Text, text.as_bytes(), Duration::from_secs(1), || {
            host_pb().read_text().unwrap().as_deref() == Some(text)
        });
        let png = noise_png(5 * 1024 * 1024, 12);
        send_clipboard(&mut peer, ClipboardKind::Png, &png, Duration::from_secs(3), || {
            host_pb().read_png().unwrap().is_some_and(|p| p == png)
        });

        peer.send(&Message::Bye { message: "done".into() });
        peer.wait_exit(Duration::from_secs(10));
    }
}
