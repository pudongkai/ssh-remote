use std::fmt;

use serde::{Deserialize, Serialize};

use crate::PROTO_VERSION;

/// Every message carried on the wire. C→H = client to host, H→C = host to client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Message {
    /// C→H: first message after the magic.
    Hello(Hello),
    /// H→C: reply to `Hello`.
    HelloAck(HelloAck),
    /// H→C: one encoded H.264 access unit.
    VideoFrame(VideoFrame),
    /// C→H: ask the encoder for an IDR frame (decoder error or late join).
    RequestKeyframe,
    /// C→H: change video quality and frame rate (same meaning as in `Hello`);
    /// the host restarts capture and encoding.
    SetVideo { quality: Quality, fps: u32 },
    /// C→H: pointer position, normalized 0..1 relative to the selected display.
    MouseMove { x: f32, y: f32 },
    /// C→H
    MouseButton { button: MouseButtonKind, down: bool },
    /// C→H
    Scroll { dx: f32, dy: f32, unit: ScrollUnit },
    /// C→H: macOS virtual keycode.
    Key { keycode: u16, down: bool },
    /// C→H: release every pressed key and button (focus lost).
    ReleaseAll,
    /// Both directions: one piece of a clipboard transfer.
    ClipboardChunk(ClipboardChunk),
    /// Both directions.
    Ping { ts_us: u64 },
    /// Both directions: echoes the `ts_us` of the matching `Ping`.
    Pong { ts_us: u64 },
    /// Both directions: fatal error; sender closes afterwards.
    Error { message: String },
    /// Both directions: orderly shutdown.
    Bye { message: String },
    /// H→C, optional: the host cannot capture or inject for a while (e.g. a
    /// Windows host on the lock screen or a UAC prompt).
    HostNotice { kind: NoticeKind },
    /// C→H: every `VideoFrame` with `seq < next_seq` has been received in full.
    /// Sent only if `HelloAck::supports_video_ack`: first with 0, as the first
    /// message after the handshake, to announce that the client confirms
    /// frames, then once per frame.
    VideoAck { next_seq: u64 },
}

/// Send-queue lane. Lower variants are written first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    Control = 0,
    Clipboard = 1,
    Video = 2,
}

impl Message {
    pub fn priority(&self) -> Priority {
        match self {
            Message::VideoFrame(_) => Priority::Video,
            Message::ClipboardChunk(_) => Priority::Clipboard,
            _ => Priority::Control,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub proto_version: u32,
    /// Index into `HelloAck::displays` (not `DisplayInfo::id`).
    pub display: u32,
    pub quality: Quality,
    /// 0 means the host default.
    pub fps: u32,
    pub client_os: Os,
}

impl Hello {
    /// Builds a `Hello` carrying the current `PROTO_VERSION` and this build's OS.
    pub fn new(display: u32, quality: Quality, fps: u32) -> Self {
        Hello { proto_version: PROTO_VERSION, display, quality, fps, client_os: Os::current() }
    }
}

/// Operating system of one end, exchanged in the handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Os {
    MacOs,
    Windows,
    Other,
}

impl Os {
    /// The OS this binary was compiled for.
    pub const fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Other
        }
    }
}

/// Kind of `Message::HostNotice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NoticeKind {
    /// Capture and input are blocked (secure desktop: lock screen, UAC).
    CaptureBlocked,
    /// Capture works again after `CaptureBlocked`.
    CaptureResumed,
}

/// Video quality preset. The host maps each to a resolution cap and bitrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Quality {
    Standard,
    #[default]
    High,
    /// Native resolution of the remote display.
    Original,
}

impl Quality {
    pub const ALL: [Quality; 3] = [Quality::Standard, Quality::High, Quality::Original];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloAck {
    pub proto_version: u32,
    pub displays: Vec<DisplayInfo>,
    pub permissions: Permissions,
    pub host_os: Os,
    /// Host package version and capability tags, see `tagged_version`.
    pub host_version: String,
}

/// Capability tag for `Message::VideoAck`. Tags travel in the version text
/// because older peers only log it, while a new field would break them.
const VIDEO_ACK_TAG: &str = "video-ack";

impl HelloAck {
    /// `host_version` text of a host that understands `Message::VideoAck`,
    /// e.g. `1.2.3+video-ack`.
    pub fn tagged_version(version: &str) -> String {
        format!("{version}+{VIDEO_ACK_TAG}")
    }

    /// Whether the host understands `Message::VideoAck`; others must not be sent one.
    pub fn supports_video_ack(&self) -> bool {
        self.host_version.split('+').skip(1).any(|tag| tag == VIDEO_ACK_TAG)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: u32,
    pub width_pt: u32,
    pub height_pt: u32,
    /// Backing scale factor (2.0 on Retina).
    pub scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Permissions {
    pub screen: bool,
    pub accessibility: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFrame {
    pub seq: u64,
    pub capture_ts_us: u64,
    pub keyframe: bool,
    pub width: u32,
    pub height: u32,
    /// H.264 Annex-B bitstream.
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButtonKind {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollUnit {
    Pixel,
    Line,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClipboardKind {
    Text,
    Png,
}

/// `seq` identifies one clipboard transfer; chunks of it arrive in `offset` order.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardChunk {
    pub seq: u64,
    pub kind: ClipboardKind,
    pub total_len: u32,
    pub offset: u32,
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}

impl VideoFrame {
    /// The message confirming this frame and all earlier ones.
    pub fn ack(&self) -> Message {
        Message::VideoAck { next_seq: self.seq.saturating_add(1) }
    }
}

// Payload bytes are omitted from Debug so logging a message stays short.
impl fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoFrame")
            .field("seq", &self.seq)
            .field("capture_ts_us", &self.capture_ts_us)
            .field("keyframe", &self.keyframe)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("data_len", &self.data.len())
            .finish()
    }
}

impl fmt::Debug for ClipboardChunk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardChunk")
            .field("seq", &self.seq)
            .field("kind", &self.kind)
            .field("total_len", &self.total_len)
            .field("offset", &self.offset)
            .field("data_len", &self.data.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{encode_frame, FrameReader};

    fn ack(host_version: &str) -> HelloAck {
        HelloAck {
            proto_version: 3,
            displays: vec![DisplayInfo { id: 3, width_pt: 1920, height_pt: 1080, scale: 1.5 }],
            permissions: Permissions { screen: true, accessibility: false },
            host_os: Os::MacOs,
            host_version: host_version.into(),
        }
    }

    /// Message bodies as encoded by commit 74e3eab, which lacks `VideoAck`.
    fn released_messages() -> Vec<(Message, &'static [u8])> {
        let hello = Hello { proto_version: 3, display: 1, quality: Quality::High, fps: 30, client_os: Os::Windows };
        let frame = VideoFrame { seq: 7, capture_ts_us: 300, keyframe: true, width: 1280, height: 720, data: vec![1, 2] };
        let chunk = ClipboardChunk { seq: 1, kind: ClipboardKind::Png, total_len: 2, offset: 0, data: vec![8, 9] };
        vec![
            (Message::Hello(hello), &[0, 3, 1, 1, 30, 1]),
            (
                Message::HelloAck(ack("0.3.4")),
                &[1, 3, 1, 3, 128, 15, 184, 8, 0, 0, 192, 63, 1, 0, 0, 5, 48, 46, 51, 46, 52],
            ),
            (Message::VideoFrame(frame), &[2, 7, 172, 2, 1, 128, 10, 208, 5, 2, 1, 2]),
            (Message::RequestKeyframe, &[3]),
            (Message::SetVideo { quality: Quality::Original, fps: 60 }, &[4, 2, 60]),
            (Message::MouseMove { x: 0.25, y: 0.75 }, &[5, 0, 0, 128, 62, 0, 0, 64, 63]),
            (Message::MouseButton { button: MouseButtonKind::Right, down: true }, &[6, 1, 1]),
            (Message::Scroll { dx: 0.0, dy: -1.0, unit: ScrollUnit::Line }, &[7, 0, 0, 0, 0, 0, 0, 128, 191, 1]),
            (Message::Key { keycode: 55, down: true }, &[8, 55, 1]),
            (Message::ReleaseAll, &[9]),
            (Message::ClipboardChunk(chunk), &[10, 1, 1, 2, 0, 2, 8, 9]),
            (Message::Ping { ts_us: 5 }, &[11, 5]),
            (Message::Pong { ts_us: 6 }, &[12, 6]),
            (Message::Error { message: "e".into() }, &[13, 1, 101]),
            (Message::Bye { message: "b".into() }, &[14, 1, 98]),
            (Message::HostNotice { kind: NoticeKind::CaptureResumed }, &[15, 1]),
        ]
    }

    fn encode(msg: &Message) -> Vec<u8> {
        encode_frame(msg).unwrap()[4..].to_vec()
    }

    /// Equal bytes in both directions mean old and new peers read each other.
    #[test]
    fn released_messages_keep_their_encoding() {
        for (msg, bytes) in released_messages() {
            assert_eq!(encode(&msg), bytes, "{msg:?}");
            assert_eq!(postcard::from_bytes::<Message>(bytes).unwrap(), msg);
        }
    }

    /// The tag only changes the version text, so an old client still decodes the reply.
    #[test]
    fn tagged_hello_ack_keeps_the_released_layout() {
        let plain = encode(&Message::HelloAck(ack("")));
        let tagged = encode(&Message::HelloAck(ack(&HelloAck::tagged_version("0.3.4"))));
        let text = b"0.3.4+video-ack";
        let (head, version) = tagged.split_at(plain.len() - 1);
        assert_eq!(head, &plain[..plain.len() - 1]);
        assert_eq!((usize::from(version[0]), &version[1..]), (text.len(), &text[..]));
    }

    #[test]
    fn video_ack_round_trip() {
        assert_eq!(encode(&Message::VideoAck { next_seq: 300 }), [16, 172, 2]);
        for next_seq in [0, 1, u64::MAX] {
            let msg = Message::VideoAck { next_seq };
            let mut reader = FrameReader::new(std::io::Cursor::new(encode_frame(&msg).unwrap()));
            assert_eq!(reader.read_message().unwrap(), Some(msg));
        }
    }

    #[test]
    fn video_ack_support_is_read_from_the_version() {
        assert!(ack(&HelloAck::tagged_version("0.3.4")).supports_video_ack());
        assert!(ack("0.3.4+video-ack+other").supports_video_ack());
        assert!(ack("0.3.4+other+video-ack").supports_video_ack());
        for version in ["", "0.3.4", "video-ack", "0.3.4-video-ack", "0.3.4+video-ack2", "0.3.4+other"] {
            assert!(!ack(version).supports_video_ack(), "{version}");
        }
    }
}
