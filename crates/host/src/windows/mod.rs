//! Native Windows platform. Session checks take the place of macOS
//! permissions and a dedicated thread keeps the display awake; until DXGI
//! capture, SendInput and the Win32 clipboard exist, video comes from the
//! synthetic source, input is only logged and the clipboard uses the
//! default backend.

pub mod displays;
pub mod dpi;
mod power;
pub mod session;

use anyhow::Result;
use sshr_clipboard::{ClipboardSync, NativeClipboard};
use sshr_proto::{DisplayInfo, Permissions};

use crate::platform::{FakePlatform, FrameSource, InputInjector, NoopInjector, Platform, SelectedDisplay};
use session::SessionState;

#[derive(Default)]
pub struct WinPlatform {
    /// Display list and frame source until DXGI capture replaces them; the
    /// two must agree on the display size.
    fake: FakePlatform,
}

impl WinPlatform {
    pub fn new() -> Self {
        WinPlatform::default()
    }
}

impl Platform for WinPlatform {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        self.fake.displays()
    }

    /// There is nothing to grant on Windows; what matters is whether this
    /// process can see and drive the desktop shown on the screen.
    fn permissions(&self) -> Permissions {
        let state = SessionState::current();
        if !state.on_console() {
            tracing::warn!(?state, "not in the active console session (session 0, remote desktop or switched user)");
            return Permissions { screen: false, accessibility: false };
        }
        if !state.desktop_usable() {
            tracing::info!(desktop = ?state.input_desktop, "lock screen or UAC prompt: cannot show or control it meanwhile");
        }
        Permissions { screen: true, accessibility: true }
    }

    fn frame_source(&self) -> Result<Box<dyn FrameSource>> {
        self.fake.frame_source()
    }

    fn input_injector(&self, display: &SelectedDisplay) -> Result<Box<dyn InputInjector>> {
        Ok(Box::new(NoopInjector { display: display.clone() }))
    }

    fn clipboard(&self) -> Box<dyn ClipboardSync> {
        Box::new(NativeClipboard::from_env())
    }

    fn keep_display_awake(&self) -> Box<dyn Send> {
        Box::new(power::keep_display_awake())
    }
}
