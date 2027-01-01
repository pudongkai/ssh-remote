//! `WinPlatform`: session checks take the place of macOS permissions, DXGI
//! Desktop Duplication captures the screen and a dedicated thread keeps the
//! display awake, Media Foundation encodes on the graphics card where possible, `SendInput` injects input and the clipboard is synced
//! through the Win32 clipboard (`NativeClipboard`).

use std::sync::Arc;

use anyhow::{Context, Result};
use sshr_clipboard::{ClipboardSync, NativeClipboard};
use sshr_proto::{DisplayInfo, Permissions};

use super::capture::DuplicationSource;
use super::input::WinInjector;
use super::session::SessionState;
use super::{displays, mf, power};
use crate::platform::{FrameSource, InputInjector, Platform, SelectedDisplay};
use crate::video::{prefer_hardware_factory, EncoderFactory, HardwareGate};

#[derive(Default)]
pub struct WinPlatform;

impl WinPlatform {
    pub fn new() -> Self {
        WinPlatform
    }
}

impl Platform for WinPlatform {
    /// One entry per desktop monitor, in `displays::enumerate` order, so a
    /// display index also names the monitor for capture and input.
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let monitors = displays::enumerate().context("list displays through DXGI")?;
        let displays: Vec<DisplayInfo> = monitors.iter().enumerate().map(|(i, m)| m.display_info(i as u32)).collect();
        tracing::debug!(?monitors, "desktop monitors");
        Ok(displays)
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
            tracing::info!(desktop = ?state.input_desktop, "input is on a secure desktop (lock screen or UAC prompt); only the system service can show or control it");
        }
        Permissions { screen: true, accessibility: true }
    }

    fn frame_source(&self) -> Result<Box<dyn FrameSource>> {
        Ok(Box::new(DuplicationSource))
    }

    fn input_injector(&self, display: &SelectedDisplay) -> Result<Box<dyn InputInjector>> {
        Ok(Box::new(WinInjector::new(display)))
    }

    fn clipboard(&self) -> Box<dyn ClipboardSync> {
        Box::new(NativeClipboard::from_env())
    }

    fn keep_display_awake(&self) -> Box<dyn Send> {
        Box::new(power::keep_display_awake())
    }

    fn encoder_factory(&self, gate: &HardwareGate) -> EncoderFactory {
        prefer_hardware_factory(gate.clone(), Arc::new(mf::hardware_encoder))
    }
}
