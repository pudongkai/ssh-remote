//! `WinInjector`: posts the client's input with `SendInput` from its own
//! `sendinput` thread, which follows the input desktop (`desktop.rs`) so
//! input reaches the lock screen and UAC prompts when the host runs as
//! SYSTEM. The target monitor (identified by device name, like capture) is
//! looked up again when the virtual desktop changes and every
//! `REFRESH_INTERVAL`, so resolution changes and hot-plugged monitors move
//! the mapping along without a new session.

use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use sshr_proto::crossbeam_channel::{self, Receiver, Sender};
use sshr_proto::{MouseButtonKind, ScrollUnit};
use windows::Win32::Foundation::{GetLastError, WIN32_ERROR};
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
use crate::windows::desktop::{send_with_reattach, InputDesktop};
use crate::windows::displays;

/// How often the target monitor is looked up while the virtual desktop
/// stays the same size (a monitor can change without changing it).
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// Events queued for the input thread before `inject` waits.
const QUEUE_CAPACITY: usize = 256;

/// Work for the input thread.
enum Command {
    Event(InputEvent),
    ReleaseAll,
}

/// Session-side handle: queues events for the `sendinput` thread, which
/// lifts held input and ends when this is dropped.
pub struct WinInjector {
    commands: Option<Sender<Command>>,
    thread: Option<JoinHandle<()>>,
}

/// State of the input thread.
struct Injector {
    input_desktop: InputDesktop,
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
    /// An injection error was logged at warn; repeats go to debug.
    error_logged: bool,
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
        let index = selected.index;
        let (commands, received) = crossbeam_channel::bounded(QUEUE_CAPACITY);
        let thread = thread::Builder::new().name("sendinput".into()).spawn(move || run(index, received));
        match thread {
            Ok(thread) => WinInjector { commands: Some(commands), thread: Some(thread) },
            Err(e) => {
                tracing::error!(error = %e, "cannot start the input thread; input is ignored");
                WinInjector { commands: None, thread: None }
            }
        }
    }
}

impl InputInjector for WinInjector {
    // Injection runs on the input thread, so its errors are logged there
    // and this only fails when that thread is gone.
    fn inject(&mut self, event: InputEvent) -> Result<()> {
        let commands = self.commands.as_ref().ok_or_else(|| anyhow!("input thread not running"))?;
        commands.send(Command::Event(event)).map_err(|_| anyhow!("input thread stopped"))
    }

    fn release_all(&mut self) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(Command::ReleaseAll);
        }
    }
}

impl Drop for WinInjector {
    fn drop(&mut self) {
        drop(self.commands.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Input thread: attaches to the input desktop, injects queued events in
/// order and lifts held input once the injector is dropped.
fn run(index: usize, commands: Receiver<Command>) {
    let mut input_desktop = InputDesktop::for_current_thread();
    let _ = input_desktop.attach();
    let mut injector = Injector::new(index, input_desktop);
    for command in commands {
        match command {
            Command::Event(event) => injector.handle(event),
            Command::ReleaseAll => injector.release_all(),
        }
    }
    injector.release_all();
    tracing::debug!(display = index, "input thread exiting");
}

impl Injector {
    fn new(index: usize, input_desktop: InputDesktop) -> Self {
        let mut injector = Injector {
            input_desktop,
            index,
            device: None,
            desktop: VirtualRect::default(),
            display: None,
            checked_at: Instant::now(),
            state: InputState::default(),
            wheel: WheelConverter::default(),
            blocked: false,
            error_logged: false,
        };
        injector.reload(virtual_screen());
        tracing::info!(
            display = index,
            device = ?injector.device,
            rect = ?injector.display,
            desktop = ?injector.desktop,
            "input injector ready; windows of elevated programs ignore it unless the host runs elevated or as the system service"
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

    /// Sends `inputs` on the input desktop, attaching again and retrying once
    /// when Windows refuses them, and logs when it starts or stops refusing.
    /// Refusal shows up for a secure desktop the host cannot open (running as
    /// the user) and other sessions; UIPI may also drop input to elevated
    /// windows with no error.
    fn post(&mut self, inputs: &[INPUT]) {
        if self.input_desktop.changed() {
            let _ = self.input_desktop.attach();
        }
        let mut error = WIN32_ERROR(0);
        let input_desktop = &mut self.input_desktop;
        let send_from = |start: usize| {
            let accepted = send(&inputs[start..]);
            if accepted < inputs.len() - start {
                // SAFETY: reads this thread's last error, set by SendInput.
                error = unsafe { GetLastError() };
            }
            accepted
        };
        let sent = send_with_reattach(inputs.len(), send_from, || input_desktop.attach().is_ok());
        let refused = sent < inputs.len();
        if refused && !self.blocked {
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

    fn handle(&mut self, event: InputEvent) {
        let Err(e) = self.inject(event) else { return };
        if std::mem::replace(&mut self.error_logged, true) {
            tracing::debug!(error = %e, ?event, "input injection failed");
        } else {
            tracing::warn!(error = %e, ?event, "input injection failed");
        }
    }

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
