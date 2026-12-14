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
    /// Host package version (`CARGO_PKG_VERSION`), for upgrade hints.
    pub host_version: String,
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
