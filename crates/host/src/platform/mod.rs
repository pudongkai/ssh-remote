//! Platform abstraction: everything OS-specific the session needs. A session
//! only talks to these traits; `create_platform` picks the implementation.

mod fake;

use std::sync::Arc;

use anyhow::Result;
use sshr_clipboard::ClipboardSync;
use sshr_proto::{DisplayInfo, Message, MouseButtonKind, NoticeKind, Permissions, ScrollUnit, SendQueue};

use crate::video::{openh264_factory, EncoderFactory, FrameSlot, HardwareGate};

pub use fake::{FakePlatform, LogClipboard, NoopInjector};

/// The display chosen by `Hello.display` (an index into `HelloAck.displays`).
#[derive(Debug, Clone, PartialEq)]
pub struct SelectedDisplay {
    pub index: usize,
    pub info: DisplayInfo,
}

/// Parameters for starting capture, already normalized by the session.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureConfig {
    pub display: SelectedDisplay,
    /// Output width upper bound in pixels; height follows the aspect ratio.
    /// Sources must emit even width and height.
    pub max_width: u32,
    pub fps: u32,
}

/// Running capture. Stopping must be idempotent; implementations should also stop on drop.
pub trait CaptureHandle: Send {
    fn stop(&mut self);
}

/// Tells the session's client about capture states it cannot see in the
/// picture (`Message::HostNotice`). Cheap to clone.
#[derive(Clone)]
pub struct Notices(SendQueue);

impl Notices {
    pub fn new(queue: SendQueue) -> Self {
        Notices(queue)
    }

    pub fn send(&self, kind: NoticeKind) {
        if self.0.send(Message::HostNotice { kind }).is_err() {
            tracing::debug!(?kind, "notice dropped: session closing");
        }
    }
}

/// Produces raw frames into the latest-frame slot. `slot.put` must not block
/// for long; the source should stop delivering once `slot.is_closed()`.
/// Sources without blocked states ignore `notices`.
pub trait FrameSource: Send {
    fn start(self: Box<Self>, config: &CaptureConfig, slot: Arc<FrameSlot>, notices: Notices) -> Result<Box<dyn CaptureHandle>>;
}

/// Input forwarded from the client. Coordinates are 0..1 relative to the selected display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    MouseMove { x: f32, y: f32 },
    MouseButton { button: MouseButtonKind, down: bool },
    Scroll { dx: f32, dy: f32, unit: ScrollUnit },
    Key { keycode: u16, down: bool },
}

impl InputEvent {
    /// The input event carried by `msg`, if it is one (`ReleaseAll` is handled separately).
    pub fn from_message(msg: &Message) -> Option<Self> {
        Some(match *msg {
            Message::MouseMove { x, y } => InputEvent::MouseMove { x, y },
            Message::MouseButton { button, down } => InputEvent::MouseButton { button, down },
            Message::Scroll { dx, dy, unit } => InputEvent::Scroll { dx, dy, unit },
            Message::Key { keycode, down } => InputEvent::Key { keycode, down },
            _ => return None,
        })
    }
}

/// Injects input into the selected display. Implementations track pressed
/// keys and buttons so `release_all` can lift them (called on `ReleaseAll`
/// and always when the session ends).
pub trait InputInjector: Send {
    fn inject(&mut self, event: InputEvent) -> Result<()>;
    fn release_all(&mut self);
}

/// OS services for the host. Shared by all sessions of one process.
pub trait Platform: Send + Sync {
    fn displays(&self) -> Result<Vec<DisplayInfo>>;
    fn permissions(&self) -> Permissions;
    fn frame_source(&self) -> Result<Box<dyn FrameSource>>;
    fn input_injector(&self, display: &SelectedDisplay) -> Result<Box<dyn InputInjector>>;
    fn clipboard(&self) -> Box<dyn ClipboardSync>;

    /// Wakes the displays and keeps them awake until the returned guard drops.
    fn keep_display_awake(&self) -> Box<dyn Send> {
        Box::new(())
    }

    /// Creates this platform's encoders. `gate` is the connection's record of
    /// hardware encoding failures, for platforms that use it.
    fn encoder_factory(&self, _gate: &HardwareGate) -> EncoderFactory {
        openh264_factory()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PlatformOptions {
    /// Use the synthetic frame source and a logging input injector. The
    /// clipboard is only synced when `SSHR_PASTEBOARD` names a private pasteboard.
    pub fake_capture: bool,
}

/// Picks the platform implementation for this process.
pub fn create_platform(opts: PlatformOptions) -> Arc<dyn Platform> {
    if opts.fake_capture {
        return Arc::new(FakePlatform::default());
    }
    native_platform()
}

#[cfg(target_os = "macos")]
fn native_platform() -> Arc<dyn Platform> {
    Arc::new(crate::macos::MacPlatform::new())
}

#[cfg(windows)]
fn native_platform() -> Arc<dyn Platform> {
    Arc::new(crate::windows::WinPlatform::new())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn native_platform() -> Arc<dyn Platform> {
    tracing::warn!("no native platform for this OS, using fake capture");
    Arc::new(FakePlatform::default())
}
