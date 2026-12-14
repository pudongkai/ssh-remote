//! The remote screen window of one session: rendering, status in the title
//! and input forwarding. The event loop in `app` owns it and feeds it events.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sshr_proto::{Message, NoticeKind, Os, Quality};
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

use crate::decode::FrameSlot;
use crate::aspect;
use crate::geometry::{fit_size, to_remote};
use crate::input::{button_message, key_message, modifiers_swapped, scroll_message, swap_modifiers};
use crate::menu::quality_label;
use crate::render::Renderer;
use crate::session::{Connected, EndReason, Event};

const TITLE_INTERVAL: Duration = Duration::from_secs(1);
/// Share of the monitor the window may cover initially.
const MAX_SCREEN_SHARE: f64 = 0.9;
/// Whether Ctrl and Cmd/Win are swapped when the two ends run different systems.
const SWAP_MODIFIERS: bool = true;

pub struct SessionView {
    label: String,
    slot: Arc<FrameSlot>,
    window: Arc<Window>,
    renderer: Renderer,
    connected: Option<Connected>,
    rtt: Option<Duration>,
    ended: Option<EndReason>,
    /// The host reported that capture is blocked (lock screen or UAC).
    capture_blocked: bool,
    fps: FpsCounter,
    frames_rendered: u64,
    next_title: Instant,
    /// Video settings last requested from the host.
    quality: Quality,
    target_fps: u32,
}

impl SessionView {
    pub fn open(event_loop: &ActiveEventLoop, label: String, quality: Quality, fps: u32, slot: Arc<FrameSlot>) -> Result<Self> {
        let attrs = Window::default_attributes()
            .with_title(format!("sshr - {label}"))
            .with_inner_size(LogicalSize::new(1280.0, 720.0));
        let window = Arc::new(event_loop.create_window(attrs).context("create window")?);
        // Text input is composed by the remote input method from raw key codes.
        window.set_ime_allowed(false);
        let renderer = Renderer::new(window.clone()).context("initialise renderer")?;
        let view = SessionView {
            label,
            slot,
            window,
            renderer,
            connected: None,
            rtt: None,
            ended: None,
            capture_blocked: false,
            fps: FpsCounter::new(Instant::now()),
            frames_rendered: 0,
            next_title: Instant::now(),
            quality,
            target_fps: fps,
        };
        view.update_title();
        Ok(view)
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    pub fn settings(&self) -> (Quality, u32) {
        (self.quality, self.target_fps)
    }

    /// Handles an event of this window. Returns false once the user closed it.
    pub fn window_event(&mut self, event: WindowEvent) -> bool {
        match event {
            WindowEvent::CloseRequested => return false,
            WindowEvent::Resized(size) => {
                self.renderer.resize(size.width, size.height);
                self.window.request_redraw();
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::KeyboardInput { event, .. } => {
                if let Some(msg) = key_message(&event) {
                    self.send(self.swap_key(msg));
                }
            }
            WindowEvent::CursorMoved { position, .. } => self.pointer_moved(position.x, position.y),
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(msg) = button_message(button, state) {
                    self.send(msg);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => self.send(scroll_message(delta, self.window.scale_factor())),
            WindowEvent::Focused(false) => self.send(Message::ReleaseAll),
            _ => {}
        }
        true
    }

    pub fn session_event(&mut self, event: Event) {
        match event {
            Event::Connected(c) => self.on_connected(c),
            Event::Frame(_) => self.window.request_redraw(),
            Event::Rtt(rtt) => self.rtt = Some(rtt),
            Event::Notice(kind) => {
                self.capture_blocked = kind == NoticeKind::CaptureBlocked;
                self.update_title();
            }
            Event::Ended(reason) => {
                if self.ended.is_none() {
                    self.ended = Some(reason);
                    self.update_title();
                }
            }
        }
    }

    /// Asks the host for new video settings; ignored until connected.
    pub fn set_video(&mut self, quality: Quality, fps: u32) {
        let changed = (quality, fps) != (self.quality, self.target_fps);
        if changed && self.connected.is_some() && self.ended.is_none() {
            tracing::info!(?quality, fps, "changing video settings");
            self.quality = quality;
            self.target_fps = fps;
            self.send(Message::SetVideo { quality, fps });
            self.update_title();
        }
    }

    /// Refreshes the title once per interval. Returns when to call again.
    pub fn tick(&mut self, now: Instant) -> Instant {
        if now >= self.next_title {
            self.fps.roll(now);
            tracing::debug!(fps = self.fps.last, rendered = self.frames_rendered, rtt = ?self.rtt, "status");
            self.update_title();
            self.next_title = now + TITLE_INTERVAL;
        }
        self.next_title
    }

    /// Applies the modifier swap for the connected host's system.
    fn swap_key(&self, msg: Message) -> Message {
        match (msg, &self.connected) {
            (Message::Key { keycode, down }, Some(c)) => {
                Message::Key { keycode: swap_modifiers(keycode, Os::current(), c.host_os, SWAP_MODIFIERS), down }
            }
            (msg, _) => msg,
        }
    }

    /// Input is dropped before the handshake and after disconnect.
    fn send(&self, msg: Message) {
        if let (Some(c), None) = (&self.connected, &self.ended) {
            let _ = c.input.send(msg);
        }
    }

    fn status(&self) -> String {
        if let Some(reason) = &self.ended {
            return format!("disconnected: {reason}");
        }
        let Some(c) = &self.connected else { return "connecting...".into() };
        let mut missing = Vec::new();
        if !c.permissions.screen {
            missing.push("screen recording");
        }
        if !c.permissions.accessibility {
            missing.push("accessibility");
        }
        let mut parts = Vec::new();
        if self.capture_blocked {
            parts.push("被控端处于锁屏或 UAC 界面".into());
        }
        if !missing.is_empty() {
            parts.push(format!("remote lacks permission: {}", missing.join(", ")));
        }
        if self.frames_rendered == 0 {
            parts.push("waiting for video".into());
        }
        let rtt = self.rtt.map_or("-".into(), |d| format!("{:.1}", d.as_secs_f64() * 1000.0));
        parts.push(format!("{:.0} fps, RTT {rtt} ms", self.fps.last));
        parts.push(format!("画质 {}", quality_label(self.quality)));
        parts.join(" | ")
    }

    fn update_title(&self) {
        self.window.set_title(&format!("sshr - {} - {}", self.label, self.status()));
    }

    fn on_connected(&mut self, c: Connected) {
        let monitor = self.window.current_monitor().map(|m| m.size().to_logical::<f64>(m.scale_factor()));
        let limit = monitor.map_or((1600.0, 1000.0), |s| (s.width * MAX_SCREEN_SHARE, s.height * MAX_SCREEN_SHARE));
        let (width, height) = fit_size((c.display.width_pt, c.display.height_pt), limit);
        let _ = self.window.request_inner_size(LogicalSize::new(width, height));
        aspect::lock_aspect_ratio(&self.window, c.display.width_pt, c.display.height_pt);
        let swapped = modifiers_swapped(Os::current(), c.host_os, SWAP_MODIFIERS);
        tracing::info!(host_os = ?c.host_os, swapped, "modifier swap decided");
        self.connected = Some(c);
        self.update_title();
    }

    fn redraw(&mut self) {
        let frame = self.slot.take();
        if let Some(frame) = &frame {
            self.renderer.upload(frame);
        }
        self.renderer.render();
        if let Some(frame) = frame {
            self.frames_rendered += 1;
            self.fps.count();
            if self.frames_rendered == 1 {
                tracing::info!(seq = frame.seq, width = frame.width, height = frame.height, "first frame rendered");
                self.update_title();
            }
        }
    }

    fn pointer_moved(&self, x: f64, y: f64) {
        if self.renderer.frame_size().is_none() {
            return;
        }
        if let Some((x, y)) = to_remote((x, y), self.renderer.viewport()) {
            self.send(Message::MouseMove { x, y });
        }
    }
}

/// Frames rendered per second, recomputed on each `roll`.
struct FpsCounter {
    frames: u32,
    since: Instant,
    last: f64,
}

impl FpsCounter {
    fn new(now: Instant) -> Self {
        FpsCounter { frames: 0, since: now, last: 0.0 }
    }

    fn count(&mut self) {
        self.frames += 1;
    }

    fn roll(&mut self, now: Instant) {
        let secs = now.duration_since(self.since).as_secs_f64();
        if secs > 0.0 {
            self.last = self.frames as f64 / secs;
        }
        self.frames = 0;
        self.since = now;
    }
}
