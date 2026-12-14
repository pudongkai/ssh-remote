//! `WinInjector`: posts the client's input with `SendInput`. The target
//! monitor (identified by device name, like capture) is looked up again when the virtual desktop changes and every
//! `REFRESH_INTERVAL`, so resolution changes and hot-plugged monitors move
//! the mapping along without a new session.

use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use sshr_proto::{MouseButtonKind, ScrollUnit};
use windows::Win32::Foundation::GetLastError;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::{monitor_rect, scancode, to_absolute, VirtualRect, WheelConverter};
use crate::input_common::{normalized_to_global, DisplayRect, InputState};
use crate::platform::{InputEvent, InputInjector, SelectedDisplay};
use crate::windows::displays;

/// How often the target monitor is looked up while the virtual desktop
/// stays the same size (a monitor can change without changing it).
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

pub struct WinInjector {
    index: usize,
    /// GDI device name of the target, fixed once found so the input follows
    /// the same monitor as capture even when display indexes shift.
    device: Option<String>,
    desktop: VirtualRect,
    display: Option<DisplayRect>,
    checked_at: Instant,
    state: InputState,
    wheel: WheelConverter,
    /// Last `SendInput` call was refused (secure desktop, other session).
    blocked: bool,
}

/// A mouse event; also used to wake the display.
pub fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, ..Default::default() } },
    }
}

fn key_input(scan: u16, extended: bool, down: bool) -> INPUT {
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wScan: scan, dwFlags: flags, ..Default::default() } },
    }
}

fn button_flags(button: MouseButtonKind, down: bool) -> MOUSE_EVENT_FLAGS {
    match (button, down) {
        (MouseButtonKind::Left, true) => MOUSEEVENTF_LEFTDOWN,
        (MouseButtonKind::Left, false) => MOUSEEVENTF_LEFTUP,
        (MouseButtonKind::Right, true) => MOUSEEVENTF_RIGHTDOWN,
        (MouseButtonKind::Right, false) => MOUSEEVENTF_RIGHTUP,
        (MouseButtonKind::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
        (MouseButtonKind::Middle, false) => MOUSEEVENTF_MIDDLEUP,
    }
}

fn virtual_screen() -> VirtualRect {
    // SAFETY: plain metric queries.
    unsafe {
        VirtualRect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

/// Posts `inputs`; returns how many Windows accepted.
pub fn send(inputs: &[INPUT]) -> usize {
    // SAFETY: fully initialized INPUTs with their own size.
    unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) as usize }
}

impl WinInjector {
    pub fn new(selected: &SelectedDisplay) -> Self {
        let mut injector = WinInjector {
            index: selected.index,
            device: None,
            desktop: VirtualRect::default(),
            display: None,
            checked_at: Instant::now(),
            state: InputState::default(),
            wheel: WheelConverter::default(),
            blocked: false,
        };
        injector.reload(virtual_screen());
        tracing::info!(
            display = selected.index,
            device = ?injector.device,
            rect = ?injector.display,
            desktop = ?injector.desktop,
            "input injector ready; windows of elevated programs ignore it unless the host runs elevated too"
        );
        injector
    }

    /// The selected monitor's rectangle, refreshed when the desktop changed.
    fn target(&mut self) -> Option<DisplayRect> {
        let desktop = virtual_screen();
        if desktop != self.desktop || self.checked_at.elapsed() >= REFRESH_INTERVAL {
            self.reload(desktop);
        }
        self.display
    }

    fn reload(&mut self, desktop: VirtualRect) {
        self.checked_at = Instant::now();
        let monitor = match &self.device {
            Some(device) => displays::monitor_named(device),
            None => displays::monitor_at(self.index),
        };
        if self.device.is_none() {
            self.device = monitor.as_ref().map(|m| m.device.clone());
        }
        let display = monitor.map(|m| monitor_rect(&m));
        if display != self.display || desktop != self.desktop {
            let device = self.device.as_deref().unwrap_or("?");
            match display {
                Some(rect) => tracing::info!(display = self.index, device, ?rect, ?desktop, "input target updated"),
                None => tracing::warn!(display = self.index, device, ?desktop, "input target monitor is gone"),
            }
        }
        self.desktop = desktop;
        self.display = display;
    }

    /// Sends `inputs` and logs when Windows starts or stops refusing them.
    /// Refusal shows up for the secure desktop (lock screen, UAC) and other
    /// sessions; UIPI may also drop input to elevated windows with no error.
    fn post(&mut self, inputs: &[INPUT]) {
        let sent = send(inputs);
        let refused = sent < inputs.len();
        if refused && !self.blocked {
            // SAFETY: reads this thread's last error.
            let error = unsafe { GetLastError() };
            tracing::warn!(sent, requested = inputs.len(), ?error, "SendInput refused input (secure desktop or UIPI)");
        } else if !refused && self.blocked {
            tracing::info!("SendInput accepts input again");
        }
        self.blocked = refused;
    }

    fn mouse_move(&mut self, x: f32, y: f32) -> Result<()> {
        let rect = self.target().ok_or_else(|| anyhow!("display {} not found", self.index))?;
        let (px, py) = normalized_to_global(rect, x, y);
        let (ax, ay) = to_absolute(px, py, self.desktop);
        self.post(&[mouse_input(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, ax, ay, 0)]);
        Ok(())
    }

    fn mouse_button(&mut self, button: MouseButtonKind, down: bool) {
        if self.state.set_button(button, down) {
            self.post(&[mouse_input(button_flags(button, down), 0, 0, 0)]);
        }
    }

    fn scroll(&mut self, dx: f32, dy: f32, unit: ScrollUnit) {
        let (h, v) = self.wheel.add(dx, dy, unit);
        let mut inputs = Vec::with_capacity(2);
        if v != 0 {
            inputs.push(mouse_input(MOUSEEVENTF_WHEEL, 0, 0, v));
        }
        if h != 0 {
            inputs.push(mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, h));
        }
        if !inputs.is_empty() {
            self.post(&inputs);
        }
    }

    fn key(&mut self, keycode: u16, down: bool) {
        let Some((scan, extended)) = scancode(keycode) else {
            tracing::debug!(keycode, "no Windows key for mac keycode; ignored");
            return;
        };
        if self.state.set_key(keycode, down) {
            self.post(&[key_input(scan, extended, down)]);
        }
    }
}

impl InputInjector for WinInjector {
    fn inject(&mut self, event: InputEvent) -> Result<()> {
        match event {
            InputEvent::MouseMove { x, y } => return self.mouse_move(x, y),
            InputEvent::MouseButton { button, down } => self.mouse_button(button, down),
            InputEvent::Scroll { dx, dy, unit } => self.scroll(dx, dy, unit),
            InputEvent::Key { keycode, down } => self.key(keycode, down),
        }
        Ok(())
    }

    /// Lifts buttons, then ordinary keys, then modifiers, like the mac injector.
    fn release_all(&mut self) {
        let (buttons, keys) = self.state.take_all();
        if buttons.is_empty() && keys.is_empty() {
            return;
        }
        tracing::info!(?buttons, ?keys, "releasing held input");
        let mut inputs: Vec<INPUT> = buttons.into_iter().map(|b| mouse_input(button_flags(b, false), 0, 0, 0)).collect();
        inputs.extend(keys.into_iter().filter_map(scancode).map(|(scan, extended)| key_input(scan, extended, false)));
        self.post(&inputs);
    }
}
