//! The event loop. It owns the menu bar, the optional home window and at most
//! one session with its screen window, and the terminal session windows
//! opened from the home window (see `term::window`).
//!
//! Command line mode connects at start and exits when the session ends; home
//! mode (opened from Finder) shows the home window, which can start sessions
//! and stays open after they end. On macOS closing the home window only
//! hides it, as usual there: the app quits from the menu or with Cmd+Q in
//! the home window (the remote window forwards Cmd+Q), and a Dock icon click
//! shows the window again. On Windows the tray icon takes the Dock's place:
//! closing the home window hides it while the icon is shown, and the app
//! quits from the icon's menu, ending the session first.
//!
//! The remote system decides the remote command. For a host whose system is
//! not known yet, the macOS command goes first; when a Windows shell answers
//! that it has no such command, the connection is made once more with the
//! Windows command. The system the host reports in its handshake is
//! remembered per target.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, PhysicalKey};
use winit::window::WindowId;

use crate::askpass::{AskOutcome, Responder};
use crate::cli::{windows_command_not_found, Args, RemoteOs};
use crate::decode::FrameSlot;
use crate::egui_window::EguiWindow;
use crate::home::{ConnState, HomeAction, HomeUi, Note};
use crate::host_service::{self, HostOp, HostReply};
use crate::keychain;
use crate::launcher::{failure_message, failure_summary};
use crate::menu::{MenuAction, SettingsMenu};
use crate::prefs::Prefs;
use crate::remote::RemoteProcess;
use crate::session::{Event, EventSink, Session};
use crate::single_instance;
use crate::term::conn::TermEvent;
use crate::term::window::{Effect, TermWindows};
use crate::tray::{self, CloseAction, Tray, TrayAction};
use crate::view::{SessionView, ViewOptions};
use crate::{start_session, Outcome};

/// How long the disconnect reason stays in the title before command line mode exits.
const EXIT_DELAY: Duration = Duration::from_secs(3);
const HOME_SIZE: LogicalSize<f64> = LogicalSize::new(540.0, 880.0);

pub enum UiEvent {
    /// From the session with this id; events of an earlier session are dropped.
    Session { id: u64, event: Event },
    /// A session stopped in the background (home mode).
    Stopped { id: u64, outcome: Outcome },
    Menu(MenuAction),
    Host(HostReply),
    /// From the terminal session connection with this id.
    Term { connection: u64, event: TermEvent },
    /// The Dock icon was clicked, or (Windows) the app was opened again.
    Reopen,
    Tray(TrayAction),
}

fn create_event_loop() -> Result<EventLoop<UiEvent>> {
    let mut builder = EventLoop::<UiEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        // Only our own menu, without key equivalents, so Cmd+Q and friends reach the remote.
        builder.with_default_menu(false);
    }
    Ok(builder.build()?)
}

/// Connects to `args` in a window and returns how the session ended.
pub fn run_cli(args: &Args) -> Result<Outcome> {
    let event_loop = create_event_loop()?;
    let mut shell = Shell::new(event_loop.create_proxy(), false);
    shell.pending = Some(args.clone());
    event_loop.run_app(&mut shell)?;
    shell.shutdown();
    shell.cli_result.unwrap_or_else(|| Err(anyhow!("window closed before connecting")))
}

/// Shows the home window until the user quits.
pub fn run_home(mut instance: single_instance::Guard) -> Result<()> {
    let event_loop = create_event_loop()?;
    let proxy = event_loop.create_proxy();
    crate::reopen::install(move || {
        let _ = proxy.send_event(UiEvent::Reopen);
    });
    let proxy = event_loop.create_proxy();
    instance.listen(move || {
        let _ = proxy.send_event(UiEvent::Reopen);
    });
    let mut shell = Shell::new(event_loop.create_proxy(), true);
    event_loop.run_app(&mut shell)?;
    shell.shutdown();
    Ok(())
}

struct Home {
    window: EguiWindow,
    ui: HomeUi,
    /// When egui asked to be drawn again without new input.
    repaint_at: Option<Instant>,
    modifiers: ModifiersState,
}

/// The current session. In home mode it outlives its window until the
/// background stop reports back.
struct Active {
    id: u64,
    target: String,
    /// What the session was started with, for a retry with the Windows command.
    args: Args,
    view: Option<SessionView>,
    session: Option<Session>,
    process: RemoteProcess,
    /// Command line mode: when to exit after the session ended.
    close_at: Option<Instant>,
    /// Home mode: answers ssh's password and host key questions.
    askpass: Option<Responder>,
    login: Login,
}

/// How the home window asked to log in to a target.
#[derive(Default)]
pub struct Login {
    /// Typed in the home window, or loaded from the keychain.
    pub password: Option<String>,
    /// Save the typed password to the keychain once it is accepted, or drop
    /// the saved one when false.
    pub remember: bool,
    pub from_keychain: bool,
}

impl Login {
    /// The typed password, else the one saved for `target`.
    pub fn resolve(target: &str, typed: Option<String>, remember: bool) -> Login {
        match typed {
            Some(password) => Login { password: Some(password), remember, from_keychain: false },
            None => {
                let saved = keychain::load(target);
                Login { from_keychain: saved.is_some(), password: saved, remember }
            }
        }
    }

    /// The same login for a second attempt; a saved password is loaded again
    /// since `Shell::start` dropped its copy.
    fn for_retry(self, target: &str) -> Login {
        match self.from_keychain {
            true => Login::resolve(target, None, self.remember),
            false => self,
        }
    }

    /// Updates the keychain after the server accepted the login.
    pub fn on_accepted(&mut self, target: &str) {
        if self.from_keychain {
            return;
        }
        match (self.password.take(), self.remember) {
            (Some(password), true) => keychain::save(target, &password),
            (Some(_), false) => keychain::forget(target),
            (None, _) => {}
        }
    }
}

struct Shell {
    proxy: EventLoopProxy<UiEvent>,
    home_mode: bool,
    home: Option<Home>,
    menu: Option<SettingsMenu>,
    /// Windows home mode: keeps the app reachable while the home window is hidden.
    tray: Option<Tray>,
    active: Option<Active>,
    terms: TermWindows,
    next_id: u64,
    /// Command line mode: the connection to open once the loop runs, and its result.
    pending: Option<Args>,
    cli_result: Option<Result<Outcome>>,
}

impl Shell {
    fn new(proxy: EventLoopProxy<UiEvent>, home_mode: bool) -> Shell {
        let term_proxy = proxy.clone();
        let terms = TermWindows::new(move |connection, event| {
            let _ = term_proxy.send_event(UiEvent::Term { connection, event });
        });
        Shell { proxy, home_mode, home: None, menu: None, tray: None, active: None, terms, next_id: 0, pending: None, cli_result: None }
    }

    fn sender(&self) -> impl Fn(UiEvent) + Send + Sync + 'static {
        let proxy = self.proxy.clone();
        move |event| {
            let _ = proxy.send_event(event);
        }
    }

    fn install_menu(&mut self) {
        let send = self.sender();
        match SettingsMenu::install(move |action| send(UiEvent::Menu(action))) {
            Ok(menu) => self.menu = Some(menu),
            Err(e) => tracing::warn!(error = %e, "cannot create menu bar"),
        }
        self.sync_menu();
    }

    fn install_tray(&mut self) {
        let send = self.sender();
        match Tray::install(move |action| send(UiEvent::Tray(action))) {
            Ok(tray) => self.tray = Some(tray),
            Err(e) => tracing::warn!(error = format!("{e:#}"), "cannot show tray icon, closing the home window will quit"),
        }
    }

    fn on_tray(&mut self, event_loop: &ActiveEventLoop, action: TrayAction) {
        match action {
            TrayAction::Show => self.show_home(),
            TrayAction::Quit => {
                tracing::info!("quit from the tray icon");
                event_loop.exit();
            }
        }
    }

    /// Checks the menu items of the session's settings, or the defaults without one.
    fn sync_menu(&self) {
        let Some(menu) = &self.menu else { return };
        if let Some(view) = self.active.as_ref().and_then(|a| a.view.as_ref()) {
            let (quality, fps) = view.settings();
            menu.show(quality, fps);
        } else if let Some(home) = &self.home {
            menu.show(home.ui.prefs.quality, home.ui.prefs.fps);
        }
    }

    fn open_home(&mut self, event_loop: &ActiveEventLoop) {
        match EguiWindow::open(event_loop, "SSH Remote", HOME_SIZE) {
            Ok(window) => {
                crate::theme::apply(window.ctx());
                self.home = Some(Home { window, ui: HomeUi::new(Prefs::load()), repaint_at: None, modifiers: ModifiersState::empty() });
                self.host_op(HostOp::Refresh);
            }
            Err(e) => {
                tracing::error!(error = format!("{e:#}"), "cannot open home window");
                event_loop.exit();
            }
        }
    }

    fn connect(&mut self, event_loop: &ActiveEventLoop, mut args: Args, login: Login) {
        let target = args.label();
        let prefs = self.prefs();
        if args.detects_remote_os() {
            args.remote_os = prefs.remote_os(&target);
        }
        tracing::info!(target, remote_os = args.remote_os.name(), "connecting");
        match self.start(event_loop, args, login, prefs.swap_modifiers(&target)) {
            Ok(active) => {
                self.active = Some(active);
                if let Some(home) = &mut self.home {
                    home.ui.conn = ConnState::Connecting(target.clone());
                    home.ui.prefs.remember(&target);
                    home.ui.prefs.save();
                }
                self.sync_menu();
            }
            Err(e) if self.home_mode => self.with_home(|ui| {
                ui.conn = ConnState::Idle;
                ui.conn_note = Some(Note::error(format!("无法连接 {target}：{e:#}")));
            }),
            Err(e) => {
                self.cli_result = Some(Err(e));
                event_loop.exit();
            }
        }
    }

    fn start(&mut self, event_loop: &ActiveEventLoop, args: Args, mut login: Login, swap_modifiers: bool) -> Result<Active> {
        self.next_id += 1;
        let id = self.next_id;
        let send = self.sender();
        let sink: EventSink = Arc::new(move |event| send(UiEvent::Session { id, event }));
        let slot = Arc::new(FrameSlot::default());
        // The responder gets its own copy; `login` keeps one to save once accepted.
        let askpass = match self.home_mode {
            true => Some(Responder::start(&args.label(), login.password.clone())?),
            false => None,
        };
        if login.from_keychain {
            login.password = None;
        }
        let session = start_session(&args, askpass.as_ref(), slot.clone(), sink)?;
        let process = session.process();
        let options = ViewOptions { label: args.label(), quality: args.quality, fps: args.fps, swap_modifiers };
        let view = match SessionView::open(event_loop, options, slot) {
            Ok(view) => view,
            Err(e) => {
                session.stop();
                return Err(e);
            }
        };
        tracing::info!(id, target = args.label(), "session started");
        let target = args.label();
        Ok(Active { id, target, args, view: Some(view), session: Some(session), process, close_at: None, askpass, login })
    }

    /// Ends the current session: right away in command line mode (exiting),
    /// in the background in home mode.
    fn finish(&mut self, event_loop: &ActiveEventLoop) {
        if !self.home_mode {
            return self.finish_cli(event_loop);
        }
        let Some(active) = &mut self.active else { return };
        active.view = None;
        let Some(session) = active.session.take() else { return };
        let (id, process, send) = (active.id, active.process.clone(), self.sender());
        std::thread::spawn(move || {
            let reason = session.stop();
            send(UiEvent::Stopped { id, outcome: Outcome::of(reason, &process) });
        });
        self.with_home(|ui| ui.conn = ConnState::Disconnecting);
        self.sync_menu();
    }

    /// Command line mode: stops the session and exits, unless it is to be
    /// retried with the Windows command.
    fn finish_cli(&mut self, event_loop: &ActiveEventLoop) {
        let args = self.active.as_ref().map(|a| a.args.clone());
        let outcome = self.stop_active();
        if let Some(retry) = args.zip(outcome.as_ref()).and_then(|(args, outcome)| windows_retry(&args, outcome)) {
            return self.connect(event_loop, retry, Login::default());
        }
        self.cli_result = outcome.map(Ok);
        event_loop.exit();
    }

    /// Stops the session synchronously; `None` if there was none.
    fn stop_active(&mut self) -> Option<Outcome> {
        let mut active = self.active.take()?;
        active.view = None;
        let reason = active.session.take()?.stop();
        Some(Outcome::of(reason, &active.process))
    }

    /// Stops whatever is still running after the event loop returned.
    fn shutdown(&mut self) {
        if let Some(outcome) = self.stop_active() {
            if self.cli_result.is_none() {
                self.cli_result = Some(Ok(outcome));
            }
        }
    }

    fn on_session_event(&mut self, event_loop: &ActiveEventLoop, id: u64, event: Event) {
        let home_mode = self.home_mode;
        let Some(active) = self.active.as_mut().filter(|a| a.id == id) else { return };
        let host_os = match &event {
            Event::Connected(c) => Some(c.host_os),
            _ => None,
        };
        let ended = matches!(event, Event::Ended(_));
        // A first try that hit a Windows shell is retried at once; any other
        // failure stays on screen for `EXIT_DELAY` so its reason can be read.
        let may_retry = match &event {
            Event::Ended(reason) => {
                active.args.detects_remote_os()
                    && windows_command_not_found(reason, active.process.exit_code(), &active.process.stderr_tail().lines())
            }
            _ => false,
        };
        if let Some(view) = &mut active.view {
            view.session_event(event);
        }
        if ended && !home_mode && active.close_at.is_none() {
            active.close_at = Some(Instant::now() + if may_retry { Duration::ZERO } else { EXIT_DELAY });
        }
        let target = active.target.clone();
        if let Some(host_os) = host_os {
            active.login.on_accepted(&target);
            let remember = active.args.command.is_none();
            if let Some(os) = RemoteOs::from_host(host_os).filter(|_| remember) {
                self.remember_remote_os(&target, os);
            }
            self.with_home(|ui| ui.conn = ConnState::Connected(target));
        }
        if ended && home_mode {
            self.finish(event_loop);
        }
    }

    fn on_stopped(&mut self, event_loop: &ActiveEventLoop, id: u64, outcome: Outcome) {
        let Some(active) = self.active.take_if(|a| a.id == id) else { return };
        tracing::info!(id, reason = %outcome.reason, exit_code = ?outcome.exit_code, "session stopped");
        if let Some(retry) = windows_retry(&active.args, &outcome) {
            let login = active.login.for_retry(&active.target);
            return self.connect(event_loop, retry, login);
        }
        let asked = active.askpass.as_ref().map(Responder::outcome).unwrap_or_default();
        if asked.password_rejected && active.login.from_keychain {
            keychain::forget(&active.target);
        }
        let note = match &outcome.reason {
            reason if reason.is_clean() => Note::info(format!("已断开与 {} 的连接。", active.target)),
            _ => login_failure_note(&active.target, asked).unwrap_or_else(|| {
                let (target, os) = (&active.target, active.args.remote_os);
                Note::error(failure_summary(target, &outcome, os)).with_detail(failure_message(target, &outcome, os))
            }),
        };
        let wants_password = asked.password_needed || asked.password_rejected;
        self.with_home(|ui| {
            ui.conn = ConnState::Idle;
            ui.conn_note = Some(note);
            if wants_password {
                ui.ask_for_password(&active.target);
            }
        });
        self.show_home();
        self.sync_menu();
    }

    fn show_home(&self) {
        if let Some(home) = &self.home {
            let window = home.window.window();
            window.set_visible(true);
            if cfg!(windows) {
                window.set_minimized(false);
            }
            window.focus_window();
        }
    }

    /// The saved settings: the home window's copy, or in command line mode the file.
    fn prefs(&self) -> Prefs {
        self.home.as_ref().map_or_else(Prefs::load, |h| h.ui.prefs.clone())
    }

    /// Records the system `target` reported, saving the settings only when it changed.
    fn remember_remote_os(&mut self, target: &str, os: RemoteOs) {
        let mut prefs = self.prefs();
        if !prefs.set_remote_os(target, os) {
            return;
        }
        tracing::info!(target, remote_os = os.name(), "remote system recorded");
        match &mut self.home {
            Some(home) => {
                home.ui.prefs = prefs;
                home.ui.prefs.save();
                home.window.window().request_redraw();
            }
            None => prefs.save(),
        }
    }

    fn on_menu(&mut self, event_loop: &ActiveEventLoop, action: MenuAction) {
        let (quality, fps) = match action {
            MenuAction::Quit => return event_loop.exit(),
            MenuAction::Quality(q) => (q, self.current_settings().1),
            MenuAction::Fps(f) => (self.current_settings().0, f),
        };
        if let Some(view) = self.view_mut() {
            view.set_video(quality, fps);
        } else {
            self.with_home(|ui| {
                ui.prefs.quality = quality;
                ui.prefs.fps = fps;
                ui.prefs.save();
            });
        }
        // A click toggles the item itself; show what is actually in effect.
        self.sync_menu();
    }

    fn view_mut(&mut self) -> Option<&mut SessionView> {
        self.active.as_mut().and_then(|a| a.view.as_mut())
    }

    fn current_settings(&self) -> (sshr_proto::Quality, u32) {
        if let Some(view) = self.active.as_ref().and_then(|a| a.view.as_ref()) {
            return view.settings();
        }
        self.home.as_ref().map_or_else(Default::default, |h| (h.ui.prefs.quality, h.ui.prefs.fps))
    }

    fn host_op(&mut self, op: HostOp) {
        self.with_home(|ui| ui.host_busy = true);
        let send = self.sender();
        host_service::spawn(op, move |reply| send(UiEvent::Host(reply)));
    }

    fn on_host_reply(&mut self, reply: HostReply) {
        self.with_home(|ui| ui.on_host_reply(reply));
    }

    /// Changes home state and redraws it; nothing in command line mode.
    fn with_home(&mut self, change: impl FnOnce(&mut HomeUi)) {
        if let Some(home) = &mut self.home {
            change(&mut home.ui);
            home.window.window().request_redraw();
        }
    }

    fn paint_home(&mut self, event_loop: &ActiveEventLoop) {
        let Some(home) = &mut self.home else { return };
        let mut actions = Vec::new();
        let delay = home.window.paint(|ui| {
            let fill = ui.visuals().panel_fill;
            egui::CentralPanel::default().frame(egui::Frame::new().fill(fill)).show(ui, |ui| actions = home.ui.show(ui));
        });
        home.repaint_at = Instant::now().checked_add(delay);
        for action in actions {
            self.on_home_action(event_loop, action);
        }
    }

    fn on_home_action(&mut self, event_loop: &ActiveEventLoop, action: HomeAction) {
        match action {
            HomeAction::Connect { target, password, remember } => {
                let Some(home) = &self.home else { return };
                let args = Args::for_target(&target, home.ui.prefs.quality, home.ui.prefs.fps, RemoteOs::Auto);
                let login = Login::resolve(&target, password, remember);
                self.connect(event_loop, args, login);
            }
            HomeAction::OpenTerminal { target, password, remember } => self.open_terminal(event_loop, &target, password, remember),
            HomeAction::Disconnect => self.finish(event_loop),
            HomeAction::Forget(target) => self.with_home(|ui| {
                keychain::forget(&target);
                ui.prefs.forget(&target);
                ui.prefs.save();
            }),
            HomeAction::DefaultsChanged => {
                self.with_home(|ui| ui.prefs.save());
                let defaults = self.home.as_ref().map(|h| (h.ui.prefs.quality, h.ui.prefs.fps));
                if let (Some((quality, fps)), Some(view)) = (defaults, self.view_mut()) {
                    view.set_video(quality, fps);
                }
                self.sync_menu();
            }
            HomeAction::SwapChanged { target, swap } => {
                self.with_home(|ui| ui.prefs.save());
                if let Some(active) = self.active.as_mut().filter(|a| a.target == target) {
                    if let Some(view) = &mut active.view {
                        view.set_swap_modifiers(swap);
                    }
                }
            }
            HomeAction::Host(op) => self.host_op(op),
            HomeAction::OpenSettings(pane) => host_service::open_settings(pane),
        }
    }

    fn open_terminal(&mut self, event_loop: &ActiveEventLoop, target: &str, password: Option<String>, remember: bool) {
        let login = Login::resolve(target, password, remember);
        let opened = self.terms.open(event_loop, target, login, self.prefs().term_font_size(target));
        self.with_home(|ui| match opened {
            Ok(()) => {
                ui.prefs.remember(target);
                ui.prefs.save();
            }
            Err(e) => ui.conn_note = Some(Note::error(format!("无法打开 {target} 的终端会话：{e:#}"))),
        });
    }

    fn on_term_effect(&mut self, event_loop: &ActiveEventLoop, effect: Effect) {
        match effect {
            Effect::None => {}
            Effect::Quit => event_loop.exit(),
            Effect::FontSize { target, step } => {
                self.with_home(|ui| {
                    ui.prefs.change_term_font_size(&target, step);
                    ui.prefs.save();
                });
                self.terms.set_font_size(&target, self.prefs().term_font_size(&target));
            }
        }
    }

    fn on_home_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        match &event {
            WindowEvent::CloseRequested => match tray::home_close_action(self.tray.is_some()) {
                CloseAction::Quit => {
                    tracing::info!("home window closed, quitting");
                    return event_loop.exit();
                }
                CloseAction::Hide => {
                    if let Some(home) = &self.home {
                        home.window.window().set_visible(false);
                    }
                    return;
                }
            },
            WindowEvent::RedrawRequested => return self.paint_home(event_loop),
            WindowEvent::ModifiersChanged(m) => {
                if let Some(home) = &mut self.home {
                    home.modifiers = m.state();
                }
            }
            WindowEvent::KeyboardInput { event: key, .. }
                if self.home.as_ref().is_some_and(|h| is_quit_shortcut(key, h.modifiers)) =>
            {
                return event_loop.exit();
            }
            // Permissions may have been changed in System Settings meanwhile.
            WindowEvent::Focused(true) if self.home.as_ref().is_some_and(|h| !h.ui.host_busy) => {
                self.host_op(HostOp::Refresh)
            }
            _ => {}
        }
        if let Some(home) = &mut self.home {
            home.window.on_event(&event);
        }
    }
}

/// Cmd+Q. The menu has no key equivalents so the remote window can forward
/// it; the home window handles it here instead.
fn is_quit_shortcut(event: &KeyEvent, modifiers: ModifiersState) -> bool {
    shortcut_letter(event, modifiers) == Some('q')
}

/// The lower-case letter just pressed together with Cmd alone. A layout
/// without Latin letters is read by key position.
pub fn shortcut_letter(event: &KeyEvent, modifiers: ModifiersState) -> Option<char> {
    if event.state != ElementState::Pressed || modifiers != ModifiersState::SUPER {
        return None;
    }
    let typed = match &event.logical_key {
        Key::Character(c) => c.chars().next().filter(char::is_ascii_alphabetic),
        _ => None,
    };
    let by_position = match event.physical_key {
        PhysicalKey::Code(KeyCode::KeyQ) => Some('q'),
        PhysicalKey::Code(KeyCode::KeyW) => Some('w'),
        _ => None,
    };
    typed.map(|c| c.to_ascii_lowercase()).or(by_position)
}

impl ApplicationHandler<UiEvent> for Shell {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.menu.is_none() {
            self.install_menu();
        }
        if self.home_mode && self.home.is_none() {
            if cfg!(windows) {
                self.install_tray();
            }
            self.open_home(event_loop);
            self.sync_menu();
        }
        if let Some(args) = self.pending.take() {
            self.connect(event_loop, args, Login::default());
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.home.as_ref().is_some_and(|h| h.window.id() == id) {
            return self.on_home_event(event_loop, event);
        }
        if self.terms.has(id) {
            let effect = self.terms.window_event(id, &event);
            return self.on_term_effect(event_loop, effect);
        }
        let Some(view) = self.active.as_mut().and_then(|a| a.view.as_mut()).filter(|v| v.id() == id) else { return };
        if !view.window_event(event) {
            self.finish(event_loop);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UiEvent) {
        match event {
            UiEvent::Session { id, event } => self.on_session_event(event_loop, id, event),
            UiEvent::Stopped { id, outcome } => self.on_stopped(event_loop, id, outcome),
            UiEvent::Menu(action) => self.on_menu(event_loop, action),
            UiEvent::Host(reply) => self.on_host_reply(reply),
            UiEvent::Term { connection, event } => self.terms.on_term_event(connection, event),
            UiEvent::Reopen => self.show_home(),
            UiEvent::Tray(action) => self.on_tray(event_loop, action),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let mut wake = self.terms.tick(now);
        if let Some(active) = &mut self.active {
            if active.close_at.is_some_and(|t| now >= t) {
                return self.finish(event_loop);
            }
            wake = wake.into_iter().chain(active.close_at).min();
            if let Some(view) = &mut active.view {
                let next = view.tick(now);
                wake = Some(wake.map_or(next, |w| w.min(next)));
            }
        }
        if let Some(home) = &mut self.home {
            match home.repaint_at {
                Some(t) if t <= now => {
                    home.repaint_at = None;
                    home.window.window().request_redraw();
                }
                Some(t) => wake = Some(wake.map_or(t, |w| w.min(t))),
                None => {}
            }
        }
        event_loop.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

/// The same connection with the Windows command, when the first try with
/// the macOS command reached a Windows shell that has no such command.
fn windows_retry(args: &Args, outcome: &Outcome) -> Option<Args> {
    if !args.detects_remote_os() || !outcome.windows_command_missing() {
        return None;
    }
    tracing::info!(target = args.label(), exit_code = ?outcome.exit_code, "remote shell is cmd or PowerShell, retrying with the Windows command");
    Some(Args { remote_os: RemoteOs::Windows, ..args.clone() })
}

/// Explains a failure caused by the login itself rather than the network.
fn login_failure_note(target: &str, asked: AskOutcome) -> Option<Note> {
    if asked.password_rejected {
        Some(Note::error(format!("{target} 的密码不正确，请重新输入。")))
    } else if asked.password_needed {
        Some(Note::error(format!("{target} 需要密码登录，请输入密码后重新连接。")))
    } else if asked.host_key_declined {
        Some(Note::info(format!("没有信任 {target} 的主机指纹，已取消连接。")))
    } else {
        None
    }
}
