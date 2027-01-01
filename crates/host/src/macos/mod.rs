//! Native macOS platform: ScreenCaptureKit capture, CGEvent input injection,
//! VideoToolbox encoding, TCC permission queries and requests, NSPasteboard
//! clipboard sync.

mod capture;
mod frame_info;
mod input;
mod input_state;
pub mod permissions;
mod pixel_buffer;
mod power;
mod vt_encoder;

use anyhow::{anyhow, Result};
use core_graphics::display::CGDisplay;
use sshr_clipboard::{ClipboardSync, NativeClipboard};
use sshr_proto::{DisplayInfo, Permissions};

use crate::platform::{FrameSource, InputInjector, Platform, SelectedDisplay};
use crate::video::{EncoderFactory, HardwareGate};

pub use capture::ScreenCaptureSource;
pub use input::MacInjector;

#[derive(Default)]
pub struct MacPlatform;

impl MacPlatform {
    pub fn new() -> Self {
        MacPlatform
    }
}

/// Size in points and backing scale of one active display.
fn display_info(id: u32) -> DisplayInfo {
    let display = CGDisplay::new(id);
    let bounds = display.bounds();
    let width_pt = bounds.size.width.round() as u32;
    let height_pt = bounds.size.height.round() as u32;
    let pixel_width = display.display_mode().map_or(0, |mode| mode.pixel_width());
    let scale = if width_pt > 0 && pixel_width > 0 { pixel_width as f32 / width_pt as f32 } else { 1.0 };
    DisplayInfo { id, width_pt, height_pt, scale }
}

impl Platform for MacPlatform {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let ids = CGDisplay::active_displays().map_err(|code| anyhow!("CGGetActiveDisplayList failed: {code}"))?;
        let displays: Vec<DisplayInfo> = ids.into_iter().map(display_info).collect();
        tracing::debug!(?displays, "active displays");
        Ok(displays)
    }

    fn permissions(&self) -> Permissions {
        permissions::current()
    }

    fn frame_source(&self) -> Result<Box<dyn FrameSource>> {
        Ok(Box::new(ScreenCaptureSource))
    }

    fn input_injector(&self, display: &SelectedDisplay) -> Result<Box<dyn InputInjector>> {
        Ok(Box::new(MacInjector::new(display)))
    }

    fn clipboard(&self) -> Box<dyn ClipboardSync> {
        Box::new(NativeClipboard::from_env())
    }

    fn keep_display_awake(&self) -> Box<dyn Send> {
        Box::new(power::keep_display_awake())
    }

    fn encoder_factory(&self, _gate: &HardwareGate) -> EncoderFactory {
        vt_encoder::videotoolbox_factory()
    }
}
