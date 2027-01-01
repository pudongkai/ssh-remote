//! The session windows of the desktop client: one per host, each with its
//! own connection, which it logs in like the remote screen does.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::Result;
use sshr_proto::term::reconnect::Failure;
use sshr_proto::term::{ClientKind, TermHello};
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::ModifiersState;
use winit::window::WindowId;

use super::conn::{Connect, ConnState, TermClient, TermEvent};
use super::ui::{TermUi, UiAction};
use crate::app::{shortcut_letter, Login};
use crate::askpass::{AskOutcome, Responder};
use crate::cli::{Args, RemoteOs};
use crate::egui_window::EguiWindow;
use crate::keychain;
use crate::remote::RemoteProcess;

const WINDOW_SIZE: LogicalSize<f64> = LogicalSize::new(1180.0, 760.0);

/// What the event loop has to do after a window handled an event.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    Quit,
    /// Change the remembered font size of this target, or reset it.
    FontSize { target: String, step: Option<i32> },
}

type Send = Arc<dyn Fn(u64, TermEvent) + std::marker::Send + Sync>;

/// All open session windows.
pub struct TermWindows {
    windows: Vec<TermWindow>,
    next_connection: u64,
    /// Delivers a connection's events to the event loop.
    send: Send,
}

impl TermWindows {
    pub fn new(send: impl Fn(u64, TermEvent) + std::marker::Send + Sync + 'static) -> TermWindows {
        TermWindows { windows: Vec::new(), next_connection: 0, send: Arc::new(send) }
    }

    /// Opens the window of `target`, or brings it to the front.
    pub fn open(&mut self, event_loop: &ActiveEventLoop, target: &str, login: Login, font_size: u32) -> Result<()> {
        if let Some(open) = self.windows.iter().find(|w| w.target == target) {
            open.window.window().set_minimized(false);
            open.window.window().focus_window();
            return Ok(());
        }
        tracing::info!(target, "opening session window");
        let window = EguiWindow::open(event_loop, &format!("{target} 终端会话"), WINDOW_SIZE)?;
        crate::theme::apply(window.ctx());
        // The shortcuts change the terminal's font size instead.
        window.ctx().options_mut(|o| o.zoom_with_keyboard = false);
        use_option_as_meta(window.window());
        let mut opened = TermWindow {
            target: target.to_string(),
            window,
            ui: TermUi::new(font_size),
            connection: 0,
            client: None,
            login,
            responder: Arc::default(),
            repaint_at: None,
            modifiers: ModifiersState::empty(),
        };
        self.next_connection += 1;
        opened.connect(self.next_connection, self.send.clone());
        self.windows.push(opened);
        Ok(())
    }

    pub fn has(&self, id: WindowId) -> bool {
        self.windows.iter().any(|w| w.window.id() == id)
    }

    pub fn on_term_event(&mut self, connection: u64, event: TermEvent) {
        if let Some(index) = self.windows.iter().position(|w| w.connection == connection) {
            self.windows[index].on_term_event(event);
            self.carry_out(index);
        }
    }

    pub fn window_event(&mut self, id: WindowId, event: &WindowEvent) -> Effect {
        let Some(index) = self.windows.iter().position(|w| w.window.id() == id) else { return Effect::None };
        let window = &mut self.windows[index];
        match event {
            WindowEvent::CloseRequested => return self.close(index),
            WindowEvent::RedrawRequested => {
                window.paint();
                return self.carry_out(index);
            }
            WindowEvent::ModifiersChanged(m) => window.modifiers = m.state(),
            WindowEvent::KeyboardInput { event: key, .. } if cfg!(target_os = "macos") => {
                match shortcut_letter(key, window.modifiers) {
                    Some('w') => return self.close(index),
                    Some('q') => return Effect::Quit,
                    _ => {}
                }
            }
            WindowEvent::Focused(true) => window.ui.on_focus(),
            _ => {}
        }
        window.window.on_event(event);
        self.carry_out(index)
    }

    fn close(&mut self, index: usize) -> Effect {
        let window = self.windows.remove(index);
        tracing::info!(target = window.target, "session window closed");
        Effect::None
    }

    /// Applies a changed font size to the window of `target`.
    pub fn set_font_size(&mut self, target: &str, size: u32) {
        for window in self.windows.iter_mut().filter(|w| w.target == target) {
            window.ui.font_size = size;
            window.window.window().request_redraw();
        }
    }

    /// Redraws windows that asked for it; returns when the next one is due.
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        for window in self.windows.iter_mut().filter(|w| w.repaint_at.is_some_and(|t| t <= now)) {
            window.repaint_at = None;
            window.window.window().request_redraw();
        }
        self.windows.iter().filter_map(|w| w.repaint_at).min()
    }

    /// Does what the window's content asked for.
    fn carry_out(&mut self, index: usize) -> Effect {
        let mut effect = Effect::None;
        loop {
            let window = &mut self.windows[index];
            let actions = window.ui.take_actions();
            if actions.is_empty() {
                return effect;
            }
            for action in actions {
                match action {
                    UiAction::Send(msg) => {
                        if let Some(client) = &window.client {
                            client.send(msg);
                        }
                    }
                    UiAction::ReadClipboard => {
                        if let Some(text) = window.window.clipboard_text() {
                            window.ui.paste(&text);
                        }
                    }
                    UiAction::Connect { password } => {
                        window.login = Login::resolve(&window.target, password, window.login.remember);
                        self.next_connection += 1;
                        window.connect(self.next_connection, self.send.clone());
                    }
                    UiAction::FontSize(step) => effect = Effect::FontSize { target: window.target.clone(), step },
                }
            }
        }
    }
}

struct TermWindow {
    target: String,
    window: EguiWindow,
    ui: TermUi,
    /// Id of the current connection; events of earlier ones are dropped.
    connection: u64,
    client: Option<TermClient>,
    login: Login,
    /// Answers ssh's questions during the current attempt.
    responder: Arc<Mutex<Option<Responder>>>,
    /// When egui asked to be drawn again without new input.
    repaint_at: Option<Instant>,
    modifiers: ModifiersState,
}

impl TermWindow {
    fn connect(&mut self, connection: u64, send: Send) {
        self.connection = connection;
        self.responder = Arc::default();
        let connect = connector(&self.target, self.login.password.clone(), self.responder.clone());
        let hello = TermHello::new("SSHRemote", ClientKind::Desktop);
        self.client = Some(TermClient::start(connect, hello, Box::new(move |event| send(connection, event))));
    }

    fn on_term_event(&mut self, event: TermEvent) {
        let failure = match &event {
            TermEvent::State(ConnState::Connected(_)) => {
                self.login.on_accepted(&self.target);
                None
            }
            TermEvent::State(ConnState::Failed { failure, .. }) => Some(*failure),
            _ => None,
        };
        self.ui.on_event(event);
        if failure == Some(Failure::AuthFailed) {
            self.on_login_failed();
        }
        self.window.window().request_redraw();
    }

    fn on_login_failed(&mut self) {
        let asked = self.asked();
        if asked.password_rejected && self.login.from_keychain {
            keychain::forget(&self.target);
        }
        if asked.password_rejected || asked.password_needed {
            self.ui.ask_password();
        }
    }

    fn asked(&self) -> AskOutcome {
        let responder = self.responder.lock().unwrap_or_else(|e| e.into_inner());
        responder.as_ref().map(Responder::outcome).unwrap_or_default()
    }

    fn paint(&mut self) {
        // Plain keys, since Ctrl+C and Ctrl+V belong to the program there.
        let typing = TermUi::typing(self.window.ctx());
        self.window.set_clipboard_shortcuts(!typing);
        let ui = &mut self.ui;
        let delay = self.window.paint(|root| ui.show(root));
        self.repaint_at = Instant::now().checked_add(delay);
    }
}

/// Starts ssh for each attempt, with the password at hand every time.
pub(super) fn connector(target: &str, password: Option<String>, responder: Arc<Mutex<Option<Responder>>>) -> Connect {
    let target = target.to_string();
    let command = Args::for_target(&target, Default::default(), 0, RemoteOs::Macos).term_command(false);
    Box::new(move || {
        let answers = Responder::start(&target, password.clone())?;
        let env = answers.env();
        *responder.lock().unwrap_or_else(|e| e.into_inner()) = Some(answers);
        RemoteProcess::spawn_quiet(&command, &env)
    })
}

/// Option is the terminal's Meta key instead of typing special characters.
#[cfg(target_os = "macos")]
fn use_option_as_meta(window: &winit::window::Window) {
    use winit::platform::macos::{OptionAsAlt, WindowExtMacOS};
    window.set_option_as_alt(OptionAsAlt::Both);
}

#[cfg(not(target_os = "macos"))]
fn use_option_as_meta(_: &winit::window::Window) {}
