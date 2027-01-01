//! Content of a session window: what the host reported, the session on
//! screen, and drawing both. Requests to the host and to the window are
//! collected in `actions`.

use std::time::Instant;

use egui::{Align, CentralPanel, Event, Frame, Key, KeyboardShortcut, Layout, Margin, Modal, Modifiers, Panel, RichText, ScrollArea, TextEdit, Ui};
use sshr_proto::term::client::{history_without_external, session_of, TAKE_OVER_UNANSWERED};
use sshr_proto::term::{ErrorCode, ExternalProcess, HistoryItem, SessionInfo, SessionKind, SessionState, MAX_INPUT_LEN};
use sshr_proto::TermMessage;

use super::conn::{ConnState, TermEvent};
use super::external::{Elsewhere, PageAction};
use super::keys;
use super::list::{kind_name, shorten, ListAction, SessionList};
use super::new_claude::{DialogAction, NewClaude};
use super::term_view::{self, TermView, ViewAction};
use crate::theme::{palette, title_font};
use crate::widgets::{message_box, primary_button, secondary_button, status_dot};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    Send(TermMessage),
    /// Read the clipboard and hand it to `TermUi::paste`.
    ReadClipboard,
    /// Connect again after a failure that is not retried by itself.
    Connect { password: Option<String> },
    /// Change the font size by this step, or reset it.
    FontSize(Option<i32>),
}

/// The session on screen.
struct Shown {
    id: u64,
    view: TermView,
    /// Its picture arrived over the current connection.
    live: bool,
    /// Size the host was last told for this window. `None` while the window
    /// does not follow the session.
    requested: Option<(u16, u16)>,
    /// Size the current connection attached with, which is that of the first
    /// picture. `None` until it did.
    attached: Option<(u16, u16)>,
    /// Its `Restart` was sent.
    restarting: bool,
}

/// Text sent from the input box while the session could not take it.
struct Queued {
    id: u64,
    text: String,
}

/// Text that was sent. The answer to the `Ping` sent after it shows that it
/// arrived.
struct Unconfirmed {
    ping: u64,
    id: u64,
    text: String,
}

enum Dialog {
    NewClaude(NewClaude),
    ConfirmClose(u64),
    ConfirmResume(HistoryItem),
    ConfirmTakeOver(ExternalProcess),
}

pub struct TermUi {
    pub font_size: u32,
    actions: Vec<UiAction>,
    conn: ConnState,
    sessions: Vec<SessionInfo>,
    history: Vec<HistoryItem>,
    home: String,
    /// Columns and rows that fit into the window.
    size: (u16, u16),
    shown: Option<Shown>,
    /// Sessions that run elsewhere. Progress of one takes the place of `shown`.
    elsewhere: Elsewhere,
    dialog: Option<Dialog>,
    /// A `Create` or `Restart` was sent and not answered yet.
    creating: bool,
    /// The current connection reported its sessions. What is known about
    /// them before that may be outdated.
    listed: bool,
    /// Last problem the host reported.
    error: Option<String>,
    input_open: bool,
    draft: String,
    queued: Vec<Queued>,
    unconfirmed: Vec<Unconfirmed>,
    /// `seq` of the last `Ping`.
    ping: u64,
    /// News that is not a problem.
    notice: Option<String>,
    /// Why text is back in the input box.
    put_back: Option<String>,
    /// Shown after a login failed for lack of a (right) password.
    password: Option<String>,
    focus: Option<egui::Id>,
    /// Height of the title bar when last drawn.
    title_height: f32,
}

/// Size assumed until the window was drawn once.
const INITIAL_SIZE: (u16, u16) = (100, 30);

/// Space for the button next to the input box.
const SEND_WIDTH: f32 = 70.0;

const QUICK_KEYS: [(&str, Key, Modifiers); 9] = [
    ("Esc", Key::Escape, Modifiers::NONE),
    ("Tab", Key::Tab, Modifiers::NONE),
    ("Shift+Tab", Key::Tab, Modifiers::SHIFT),
    ("Ctrl+C", Key::C, Modifiers::CTRL),
    ("↑", Key::ArrowUp, Modifiers::NONE),
    ("↓", Key::ArrowDown, Modifiers::NONE),
    ("1", Key::Num1, Modifiers::NONE),
    ("2", Key::Num2, Modifiers::NONE),
    ("3", Key::Num3, Modifiers::NONE),
];

impl TermUi {
    pub fn new(font_size: u32) -> TermUi {
        TermUi {
            font_size,
            actions: Vec::new(),
            conn: ConnState::Connecting,
            sessions: Vec::new(),
            history: Vec::new(),
            home: String::new(),
            size: INITIAL_SIZE,
            shown: None,
            elsewhere: Elsewhere::default(),
            dialog: None,
            creating: false,
            listed: false,
            error: None,
            input_open: false,
            draft: String::new(),
            queued: Vec::new(),
            unconfirmed: Vec::new(),
            ping: 0,
            notice: None,
            put_back: None,
            password: None,
            focus: None,
            title_height: 0.0,
        }
    }

    pub fn take_actions(&mut self) -> Vec<UiAction> {
        std::mem::take(&mut self.actions)
    }

    fn send(&mut self, msg: TermMessage) {
        self.actions.push(UiAction::Send(msg));
    }

    fn connected(&self) -> bool {
        matches!(self.conn, ConnState::Connected(_))
    }

    fn info(&self, id: u64) -> Option<&SessionInfo> {
        self.sessions.iter().find(|s| s.id == id)
    }

    fn running(&self, id: u64) -> bool {
        self.info(id).is_some_and(|s| s.state == SessionState::Running)
    }

    /// The host has forgotten the pictures of sessions that ended with it.
    fn has_picture(&self, id: u64) -> bool {
        self.info(id).is_some_and(|s| s.state != SessionState::Lost)
    }

    // Events from the connection.

    pub fn on_event(&mut self, event: TermEvent) {
        match event {
            TermEvent::State(state) => self.on_state(state),
            TermEvent::Message(msg) => self.on_message(msg),
        }
    }

    fn on_state(&mut self, state: ConnState) {
        if let Some(shown) = &mut self.shown {
            shown.live = false;
            shown.attached = None;
            shown.restarting = false;
        }
        self.creating = false;
        self.listed = false;
        self.elsewhere.on_disconnected();
        self.return_unconfirmed();
        if let ConnState::Connected(ack) = &state {
            self.home = ack.home_dir.clone();
            self.password = None;
            self.error = None;
            self.actions.extend(self.elsewhere.on_connected(&ack.host_version).map(UiAction::Send));
        }
        self.conn = state;
        if self.connected() {
            self.send(TermMessage::ListHistory);
            // An answer lost with the old connection is asked for again.
            if let Some(Dialog::NewClaude(_)) = self.dialog {
                self.send(TermMessage::ListDirs { path: None });
            }
        }
    }

    /// Asks for a password below the reason of the failed login.
    pub fn ask_password(&mut self) {
        self.password = Some(String::new());
        self.focus = Some(password_id());
    }

    fn on_message(&mut self, msg: TermMessage) {
        match msg {
            TermMessage::Sessions(list) => self.on_sessions(list),
            TermMessage::History(items) => self.history = items,
            TermMessage::Dirs { recent, path, entries } => {
                if let Some(Dialog::NewClaude(dialog)) = &mut self.dialog {
                    dialog.on_dirs(recent, path, entries);
                }
            }
            TermMessage::Created(info) => self.on_created(info),
            TermMessage::SessionChanged(info) => self.on_changed(info),
            TermMessage::Snapshot { id, data } => self.on_snapshot(id, &data),
            TermMessage::Output { id, data } => {
                if let Some(shown) = self.shown.as_mut().filter(|s| s.id == id) {
                    let reply = shown.view.process(&data);
                    self.answer(id, reply);
                }
            }
            TermMessage::Removed { id } => {
                self.sessions.retain(|s| s.id != id);
                self.leave_if_gone();
            }
            TermMessage::Pong { seq } => self.unconfirmed.retain(|sent| sent.ping > seq),
            TermMessage::Error { code, message } => self.on_error(code, message),
            TermMessage::ExternalSessions(list) => {
                if self.elsewhere.on_list(list) {
                    self.send(TermMessage::ListHistory);
                }
            }
            TermMessage::Progress { .. } => self.elsewhere.on_progress(&msg),
            TermMessage::TakeOverFailed { claude_session_id, message }
                if self.elsewhere.on_take_over_failed(&claude_session_id) =>
            {
                tracing::warn!(claude_session_id, message, "session not taken over");
                self.error = Some(message);
            }
            _ => {}
        }
    }

    fn on_sessions(&mut self, list: Vec<SessionInfo>) {
        self.sessions = list;
        self.listed = true;
        self.leave_if_gone();
        let lost = self.shown.as_ref().is_some_and(|s| self.info(s.id).is_some_and(|i| i.state == SessionState::Lost));
        if let Some(shown) = &mut self.shown {
            if lost {
                (shown.requested, shown.attached) = (None, None);
            }
            // The connection attached the followed session again by itself.
            shown.attached = shown.attached.or(shown.requested);
        }
        self.follow();
        self.sync_size();
        self.open_continued();
    }

    /// Opens the session of a `TakeOver` whose answer was lost, once it runs.
    fn open_continued(&mut self) {
        let Some((process, info)) = self.elsewhere.take_continued(&self.sessions, Instant::now()) else { return };
        tracing::info!(id = info.id, pid = process.pid, "found the session after a lost answer");
        if self.still_waits_for(process) {
            self.open(info.id);
        } else {
            self.notice = Some(continued_notice(&info.title));
        }
    }

    /// Reports a `TakeOver` whose answer was lost and whose session did not
    /// appear in time.
    fn give_up_continuing(&mut self, now: Instant) {
        if let Some(claude_session_id) = self.elsewhere.give_up(now) {
            tracing::warn!(claude_session_id, "no session after a lost answer");
            self.error = Some(TAKE_OVER_UNANSWERED.into());
        }
    }

    /// Whether the user has not gone to another session, or begun to create
    /// one, since taking `process` over. Keys meant for that one must not
    /// reach the new one.
    fn still_waits_for(&self, process: ExternalProcess) -> bool {
        let creating = self.creating || matches!(self.dialog, Some(Dialog::NewClaude(_)));
        !creating && self.shown.is_none() && self.elsewhere.watched().is_none_or(|watched| watched == process)
    }

    /// The host subscribed this connection to a session it just started.
    fn on_created(&mut self, info: SessionInfo) {
        let (id, size) = (info.id, Some((info.cols, info.rows)));
        if let Some(process) = self.elsewhere.on_created(&info) {
            tracing::info!(id, pid = process.pid, "session taken over");
            self.refresh_if_started(&info);
            if !self.still_waits_for(process) {
                self.send(TermMessage::Detach { id });
                self.notice = Some(continued_notice(&info.title));
                self.update_session(info);
                return;
            }
        } else {
            self.dialog = None;
            self.creating = false;
            self.refresh_if_started(&info);
        }
        self.error = None;
        self.update_session(info);
        self.switch_to(id);
        if let Some(shown) = &mut self.shown {
            (shown.requested, shown.attached) = (size, size);
        }
        self.sync_size();
    }

    fn on_changed(&mut self, info: SessionInfo) {
        let (id, cols, rows) = (info.id, info.cols, info.rows);
        let was_running = self.running(id);
        let started = !was_running && info.state == SessionState::Running;
        self.refresh_if_started(&info);
        self.update_session(info);
        if let Some(shown) = self.shown.as_mut().filter(|s| s.id == id) {
            if shown.live {
                shown.view.set_size(cols, rows);
            } else if started && self.listed {
                // The host refused to attach the session while it had no
                // picture of it.
                shown.requested = None;
            } else if shown.attached.is_some() && shown.requested == Some((cols, rows)) {
                // A later size was applied before any picture came: the host
                // replaced the first picture by one of this size.
                shown.attached = shown.requested;
            }
        }
        self.follow();
        if was_running && !self.running(id) {
            self.return_undeliverable();
            self.send(TermMessage::ListHistory);
        }
        if self.listed {
            self.open_continued();
        }
    }

    /// Fetches the history, which marks the conversations that are running, if
    /// `info` is news of another one.
    fn refresh_if_started(&mut self, info: &SessionInfo) {
        if info.kind == SessionKind::Claude && info.state == SessionState::Running && !self.running(info.id) {
            self.send(TermMessage::ListHistory);
        }
    }

    fn on_snapshot(&mut self, id: u64, data: &[u8]) {
        let running = self.running(id);
        let session_size = self.info(id).map(|s| (s.cols, s.rows));
        let Some(shown) = self.shown.as_mut().filter(|s| s.id == id) else { return };
        let first = shown.attached.filter(|_| running && !shown.live);
        let Some(size) = first.or(session_size) else { return };
        shown.view.restore(size.0, size.1, data);
        shown.live = true;
        if running {
            let (ready, waiting) = std::mem::take(&mut self.queued).into_iter().partition(|q| q.id == id);
            self.queued = waiting;
            for Queued { text, .. } in ready {
                self.submit(id, text);
            }
        }
    }

    fn on_error(&mut self, code: ErrorCode, message: String) {
        tracing::warn!(?code, message, "the host refused a request");
        // A session without a picture refuses the `Attach` sent before the
        // `Restart`, which is still to be answered then.
        let of_attach = self.shown.as_mut().is_some_and(|s| s.restarting && !s.live && s.attached.take().is_some());
        if !of_attach {
            self.creating = false;
            self.shown.iter_mut().for_each(|s| s.restarting = false);
        }
        match &mut self.dialog {
            Some(Dialog::NewClaude(dialog)) if code != ErrorCode::ClaudeNotFound => dialog.error = Some(message),
            _ => self.error = Some(message),
        }
        self.follow();
    }

    fn update_session(&mut self, info: SessionInfo) {
        match self.sessions.iter_mut().find(|s| s.id == info.id) {
            Some(known) => *known = info,
            None => self.sessions.push(info),
        }
    }

    fn leave_if_gone(&mut self) {
        if self.shown.as_ref().is_some_and(|s| self.info(s.id).is_none()) {
            self.shown = None;
        }
        self.return_undeliverable();
    }

    /// Puts queued text back into the input box when its session ended.
    fn return_undeliverable(&mut self) {
        let queued = std::mem::take(&mut self.queued);
        let (waiting, returned): (Vec<_>, Vec<_>) = queued.into_iter().partition(|q| self.running(q.id));
        self.queued = waiting;
        if !returned.is_empty() {
            let texts = returned.into_iter().map(|q| q.text).collect();
            self.put_back(texts, "会话已结束，没有发出的内容放回了输入框。".into());
        }
    }

    /// Puts text back into the input box that may have been lost with the
    /// connection. Only the user can tell from the screen whether it arrived.
    fn return_unconfirmed(&mut self) {
        let returned = std::mem::take(&mut self.unconfirmed);
        let Some(last) = returned.last() else { return };
        let title = self.info(last.id).map(|s| s.title.clone()).unwrap_or_default();
        let why = format!("连接断开时，发给“{title}”的内容可能没有送到，已放回输入框。请等画面恢复后确认，再决定要不要重发。");
        self.put_back(returned.into_iter().map(|sent| sent.text).collect(), why);
    }

    /// Puts `texts` in front of what is being written.
    fn put_back(&mut self, mut texts: Vec<String>, why: String) {
        texts.extend(Some(std::mem::take(&mut self.draft)).filter(|d| !d.is_empty()));
        self.draft = texts.join("\n");
        self.input_open = true;
        self.put_back = Some(why);
    }

    // Requests to the host.

    fn open(&mut self, id: u64) {
        self.error = None;
        if self.shown.as_ref().is_some_and(|s| s.id == id) {
            self.focus = Some(term_view::terminal_id());
            return;
        }
        self.switch_to(id);
        self.attach(id);
    }

    /// Asks for the picture of `id`, unless the host did not keep one.
    fn attach(&mut self, id: u64) {
        if self.has_picture(id) {
            let (cols, rows) = self.size;
            self.send(TermMessage::Attach { id, cols, rows });
            if let Some(shown) = self.shown.as_mut().filter(|s| s.id == id) {
                (shown.requested, shown.attached) = (Some(self.size), Some(self.size));
            }
        }
    }

    /// Attaches the session on screen if the window does not follow it, for
    /// example after another client restarted it. The answer to a request
    /// under way comes first, because it may do the same.
    fn follow(&mut self) {
        let unfollowed = self.shown.as_ref().filter(|s| s.requested.is_none()).map(|s| s.id);
        if let Some(id) = unfollowed.filter(|&id| self.listed && !self.creating && self.has_picture(id)) {
            tracing::info!(id, "following the session on screen again");
            self.attach(id);
        }
    }

    /// Shows `id`, whose picture follows, instead of the current session.
    fn switch_to(&mut self, id: u64) {
        if let Some(old) = self.shown.take().filter(|s| s.id != id) {
            self.send(TermMessage::Detach { id: old.id });
        }
        self.actions.extend(self.elsewhere.close().map(UiAction::Send));
        let view = TermView::new(self.size.0, self.size.1);
        self.shown = Some(Shown { id, view, live: false, requested: None, attached: None, restarting: false });
        self.focus = Some(term_view::terminal_id());
    }

    /// Shows the progress of a session elsewhere instead of the current one.
    fn watch(&mut self, process: ExternalProcess) {
        let Some(request) = self.elsewhere.open(process) else { return };
        self.error = None;
        if let Some(old) = self.shown.take() {
            self.send(TermMessage::Detach { id: old.id });
        }
        self.send(request);
    }

    /// Shows the progress of this Claude session if it runs elsewhere, where
    /// it must not be started a second time.
    fn watch_if_elsewhere(&mut self, claude_session_id: &str) -> bool {
        let process = self.elsewhere.process_of(claude_session_id);
        process.map(|process| self.watch(process)).is_some()
    }

    fn resume(&mut self, item: &HistoryItem) {
        if !self.watch_if_elsewhere(&item.claude_session_id) {
            self.create(SessionKind::Claude, item.cwd.clone(), Some(item.claude_session_id.clone()));
        }
    }

    fn take_over(&mut self, process: ExternalProcess) {
        self.error = None;
        self.actions.extend(self.elsewhere.take_over(process, self.size).map(UiAction::Send));
    }

    fn create(&mut self, kind: SessionKind, cwd: String, resume: Option<String>) {
        if self.creating {
            return;
        }
        self.creating = true;
        self.error = None;
        if let Some(claude_session_id) = &resume {
            self.elsewhere.stop_searching(claude_session_id);
        }
        let (cols, rows) = self.size;
        self.send(TermMessage::Create { kind, cwd, resume, cols, rows });
    }

    fn restart(&mut self, id: u64) {
        let claude_session_id = self.info(id).and_then(|s| s.claude_session_id.clone());
        if let Some(claude_session_id) = claude_session_id {
            if self.watch_if_elsewhere(&claude_session_id) {
                return;
            }
            self.elsewhere.stop_searching(&claude_session_id);
        }
        self.creating = true;
        self.error = None;
        if let Some(shown) = self.shown.as_mut().filter(|s| s.id == id) {
            shown.restarting = true;
        }
        self.send(TermMessage::Restart { id });
    }

    /// Sends bytes to the session on screen. Without a connection they are
    /// dropped, so that a pile of keys is not executed blindly afterwards.
    fn input(&mut self, data: Vec<u8>) {
        let Some(id) = self.shown.as_ref().filter(|s| s.live && self.running(s.id)).map(|s| s.id) else { return };
        for part in data.chunks(MAX_INPUT_LEN) {
            self.send(TermMessage::Input { id, data: part.to_vec() });
        }
    }

    /// Answers a question of the program. Input makes the session take this
    /// window's size, so a window that is not in use stays silent.
    fn answer(&mut self, id: u64, reply: Vec<u8>) {
        if self.info(id).is_some_and(|s| (s.cols, s.rows) == self.size) {
            self.input(reply);
        }
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(shown) = &self.shown {
            let data = shown.view.paste(text);
            self.input(data);
        }
    }

    /// Types `text` into the session on screen as one paste, then Enter.
    fn submit(&mut self, id: u64, text: String) {
        self.paste(&text);
        self.input(b"\r".to_vec());
        self.ping += 1;
        self.send(TermMessage::Ping { seq: self.ping });
        self.unconfirmed.push(Unconfirmed { ping: self.ping, id, text });
    }

    fn send_draft(&mut self) {
        let text = self.draft.trim_end().to_string();
        let Some((id, live)) = self.shown.as_ref().map(|s| (s.id, s.live)) else { return };
        if text.is_empty() {
            return;
        }
        if !self.running(id) {
            self.error = Some("会话已结束，恢复后再发送。".into());
            return;
        }
        self.draft.clear();
        self.put_back = None;
        if live {
            self.submit(id, text);
        } else {
            self.queued.push(Queued { id, text });
        }
    }

    /// The window came to the front: the session takes its size again.
    pub fn on_focus(&mut self) {
        let Some(id) = self.shown.as_ref().filter(|s| s.live).map(|s| s.id) else { return };
        if self.running(id) && self.info(id).is_some_and(|s| (s.cols, s.rows) != self.size) {
            self.resize(id);
        }
    }

    fn set_size(&mut self, size: (u16, u16)) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.sync_size();
    }

    /// Gives the running session this window's size if the host was told
    /// another one. Waits until the current connection attached the session:
    /// the size of its first picture would be unknown otherwise.
    fn sync_size(&mut self) {
        let outdated = self.shown.as_ref().filter(|s| s.attached.is_some() && s.requested != Some(self.size));
        if let Some(id) = outdated.map(|s| s.id).filter(|&id| self.running(id)) {
            self.resize(id);
        }
    }

    fn resize(&mut self, id: u64) {
        let (cols, rows) = self.size;
        self.send(TermMessage::Resize { id, cols, rows });
        if let Some(shown) = self.shown.as_mut().filter(|s| s.id == id) {
            shown.requested = Some(self.size);
        }
    }

    // Drawing.

    pub fn show(&mut self, ui: &mut Ui) {
        let now = Instant::now();
        self.give_up_continuing(now);
        if let Some(at) = self.elsewhere.give_up_at() {
            ui.ctx().request_repaint_after(at.saturating_duration_since(now));
        }
        self.font_shortcuts(ui);
        let fill = ui.visuals().panel_fill;
        let side = Frame::new().fill(fill).inner_margin(Margin::symmetric(10, 0));
        Panel::left("sessions").frame(side).default_size(270.0).size_range(200.0..=460.0).show(ui, |ui| self.list_panel(ui));
        let bar = Frame::new().fill(fill).inner_margin(Margin::symmetric(10, 6));
        let title = Panel::top("title").frame(bar).show(ui, |ui| self.title_bar(ui));
        // A panel gets the height of its content one frame late.
        let height = title.response.rect.height();
        if std::mem::replace(&mut self.title_height, height) != height {
            ui.ctx().request_repaint();
        }
        if self.elsewhere.watched().is_some() {
            let page = Frame::new().fill(fill).inner_margin(Margin { left: 16, right: 6, top: 4, bottom: 4 });
            CentralPanel::default().frame(page).show(ui, |ui| self.elsewhere.show_progress(ui, self.font_size as f32));
        } else {
            Panel::bottom("input").frame(bar).show(ui, |ui| self.input_bar(ui));
            CentralPanel::default().frame(Frame::new().fill(term_view::BACKGROUND)).show(ui, |ui| self.terminal(ui));
        }
        self.show_dialog(ui);
        if let Some(id) = self.focus.take() {
            ui.memory_mut(|m| m.request_focus(id));
        }
    }

    /// Whether the terminal has the keyboard.
    pub fn typing(ctx: &egui::Context) -> bool {
        ctx.memory(|m| m.has_focus(term_view::terminal_id()))
    }

    fn font_shortcuts(&mut self, ui: &Ui) {
        for (key, step) in [(Key::Plus, Some(1)), (Key::Equals, Some(1)), (Key::Minus, Some(-1)), (Key::Num0, None)] {
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, key)) {
                self.actions.push(UiAction::FontSize(step));
            }
        }
    }

    fn list_panel(&mut self, ui: &mut Ui) {
        let list = SessionList {
            sessions: &self.sessions,
            external: self.elsewhere.sessions(),
            history: &history_without_external(&self.history, self.elsewhere.sessions()),
            home: &self.home,
            shown: self.shown.as_ref().map(|s| s.id),
            watched: self.elsewhere.watched(),
            connected: self.connected(),
        };
        match list.show(ui) {
            None => {}
            Some(ListAction::Open(id)) => self.open(id),
            Some(ListAction::Close(id)) if self.running(id) => self.dialog = Some(Dialog::ConfirmClose(id)),
            Some(ListAction::Close(id)) => self.send(TermMessage::Close { id }),
            Some(ListAction::Watch(process)) => self.watch(process),
            Some(ListAction::Resume(item)) => match session_of(&item, &self.sessions) {
                Some(id) => self.open(id),
                None => self.dialog = Some(Dialog::ConfirmResume(item)),
            },
            Some(ListAction::NewClaude) => {
                self.dialog = Some(Dialog::NewClaude(NewClaude::default()));
                self.send(TermMessage::ListDirs { path: None });
            }
            Some(ListAction::NewShell) => self.create(SessionKind::Shell, "~".into(), None),
            Some(ListAction::Refresh) => self.send(TermMessage::ListHistory),
        }
    }

    fn title_bar(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let session = self.shown.as_ref().and_then(|s| self.info(s.id));
        let heading = session
            .map(|info| (info.title.clone(), format!("{} · {}", kind_name(info.kind), shorten(&info.cwd, &self.home))))
            .or_else(|| self.elsewhere.heading(&self.home));
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (text, color) = match &self.conn {
                    ConnState::Connected(_) => ("已连接", p.green),
                    ConnState::Connecting => ("正在连接…", p.orange),
                    ConnState::Reconnecting { .. } => ("重连中…", p.orange),
                    ConnState::Failed { .. } => ("未连接", p.red),
                };
                status_dot(ui, text, color);
                for (label, step, hint) in [("A+", 1, "放大字号"), ("A-", -1, "缩小字号")] {
                    if ui.button(RichText::new(label).size(12.0)).on_hover_text(hint).clicked() {
                        self.actions.push(UiAction::FontSize(Some(step)));
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let Some((title, detail)) = heading else {
                        ui.label(RichText::new("没有打开会话").color(p.muted));
                        return;
                    };
                    ui.label(RichText::new(title).font(title_font(ui.ctx(), 14.0)));
                    ui.add(egui::Label::new(RichText::new(detail).size(12.0).color(p.muted)).truncate());
                });
            });
        });
        self.notices(ui);
    }

    /// Connection trouble, errors and what to do about a finished session.
    fn notices(&mut self, ui: &mut Ui) {
        match self.conn.clone() {
            ConnState::Reconnecting { reason } => {
                message_box(ui, &format!("{reason}，正在自动重连。会话在被控端继续运行，这期间按键不会发送。"), None, false);
            }
            ConnState::Failed { message, .. } => {
                message_box(ui, &message, None, true);
                self.connect_again(ui);
            }
            _ => {}
        }
        dismissible(ui, &mut self.error, true);
        dismissible(ui, &mut self.notice, false);
        dismissible(ui, &mut self.put_back, false);
        match self.elsewhere.show_header(ui, self.connected()) {
            Some(PageAction::TakeOver(process)) => self.dialog = Some(Dialog::ConfirmTakeOver(process)),
            Some(PageAction::OpenSession(id)) => self.open(id),
            None => {}
        }
        let finished = self.shown.as_ref().and_then(|s| self.info(s.id)).filter(|s| s.state != SessionState::Running);
        let Some(info) = finished else { return };
        let id = info.id;
        let text = match info.state {
            SessionState::Exited { code } => format!("会话已结束（退出码 {code}）。"),
            _ => "被控端的会话服务重启过，这个会话已结束，之前的画面没有保留。".into(),
        };
        ui.horizontal(|ui| {
            if primary_button(ui, "恢复", self.connected() && !self.creating).clicked() {
                self.restart(id);
            }
            ui.label(RichText::new(text).size(13.0));
        });
    }

    fn connect_again(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let mut submit = false;
            if let Some(password) = &mut self.password {
                let field = ui.add(TextEdit::singleline(password).id(password_id()).password(true).hint_text("密码"));
                submit = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            }
            if primary_button(ui, "重新连接", true).clicked() || submit {
                self.connect_by_hand();
            }
        });
    }

    fn connect_by_hand(&mut self) {
        let password = self.password.take().filter(|p| !p.is_empty());
        // The new connection does not know the session on screen.
        if let Some(shown) = &mut self.shown {
            shown.requested = None;
        }
        self.elsewhere.on_connection_replaced();
        self.actions.push(UiAction::Connect { password });
    }

    fn input_bar(&mut self, ui: &mut Ui) {
        if self.input_open {
            self.input_box(ui);
        }
        let usable = self.shown.as_ref().is_some_and(|s| s.live && self.running(s.id));
        ui.horizontal(|ui| {
            for (label, key, modifiers) in QUICK_KEYS {
                if ui.add_enabled(usable, egui::Button::new(RichText::new(label).size(12.5))).clicked() {
                    let application_cursor = self.shown.as_ref().is_some_and(|s| s.view.application_cursor());
                    self.input(keys::encode(key, modifiers, application_cursor).unwrap_or_else(|| label.into()));
                    self.focus = Some(term_view::terminal_id());
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.selectable_label(self.input_open, "输入框").on_hover_text("在单独的输入框里写多行内容，再一起发送").clicked() {
                    self.input_open = !self.input_open;
                    self.focus = Some(if self.input_open { draft_id() } else { term_view::terminal_id() });
                }
            });
        });
    }

    fn input_box(&mut self, ui: &mut Ui) {
        let focused = ui.memory(|m| m.has_focus(draft_id()));
        let enter = focused && ui.input_mut(take_plain_enter);
        ui.horizontal(|ui| {
            let width = ui.available_width() - SEND_WIDTH;
            let field = TextEdit::multiline(&mut self.draft)
                .id(draft_id())
                .hint_text("Enter 发送，Shift+Enter 换行")
                .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                .desired_rows(3)
                .desired_width(width);
            ScrollArea::vertical().max_width(width).max_height(140.0).show(ui, |ui| ui.add(field));
            if secondary_button(ui, "发送", self.shown.is_some()).clicked() || enter {
                self.send_draft();
            }
        });
        if !self.queued.is_empty() {
            let text = format!("{} 条内容等重连后发送", self.queued.len());
            ui.label(RichText::new(text).size(12.0).color(palette(ui).orange));
        }
    }

    fn terminal(&mut self, ui: &mut Ui) {
        let font_size = self.font_size as f32;
        // The notice about a lost connection takes space only for a while,
        // which is no reason to lay the program out again.
        if self.connected() {
            self.set_size(term_view::size_for(ui, ui.available_size(), font_size));
        }
        let Some(shown) = &mut self.shown else {
            let hint = if self.connected() { "从左边选择会话，或新建一个" } else { "" };
            ui.centered_and_justified(|ui| ui.label(RichText::new(hint).color(egui::Color32::GRAY)));
            return;
        };
        for action in shown.view.show(ui, font_size) {
            match action {
                ViewAction::Input(data) => self.input(data),
                ViewAction::Paste => self.actions.push(UiAction::ReadClipboard),
            }
        }
    }

    fn show_dialog(&mut self, ui: &Ui) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let mut keep = true;
        // Requests are lost without a connection.
        let connected = self.connected();
        let frame = Frame::popup(ui.style()).inner_margin(20);
        let modal = Modal::new(egui::Id::unique("dialog")).frame(frame).show(ui.ctx(), |ui| match &mut dialog {
            Dialog::NewClaude(dialog) => match dialog.show(ui, &self.home, connected && !self.creating) {
                Some(DialogAction::Browse(path)) => self.send(TermMessage::ListDirs { path: Some(path) }),
                // Stays open until the session exists, to show why it does not.
                Some(DialogAction::Create(cwd)) => self.create(SessionKind::Claude, cwd, None),
                Some(DialogAction::Cancel) => keep = false,
                None => {}
            },
            Dialog::ConfirmClose(id) => {
                let title = self.info(*id).map(|s| s.title.clone()).unwrap_or_default();
                let text = format!("“{title}”还在运行，关闭会结束里面的程序。");
                if let Some(confirmed) = confirm(ui, &text, "结束并关闭", connected) {
                    keep = false;
                    if confirmed {
                        self.send(TermMessage::Close { id: *id });
                    }
                }
            }
            Dialog::ConfirmResume(item) => {
                let text = format!(
                    "恢复“{}”，接着原来的对话。\n\n正在别的终端里运行的会话列在“其他位置运行中”，请到那里继续。\
                     没有列出、但你知道它还在运行的，请先在那边关掉，两边同时写会弄乱会话记录。",
                    item.title
                );
                if let Some(confirmed) = confirm(ui, &text, "恢复", connected && !self.creating) {
                    keep = false;
                    if confirmed {
                        self.resume(item);
                    }
                }
            }
            // The text follows the state of the session while it is open.
            Dialog::ConfirmTakeOver(process) => match self.elsewhere.ready_for_take_over(*process) {
                Some(session) => {
                    if let Some(confirmed) = confirm(ui, &session.take_over_prompt(), "结束那边并继续", connected) {
                        keep = false;
                        if confirmed {
                            self.take_over(*process);
                        }
                    }
                }
                None => keep = false,
            },
        });
        if keep && !modal.should_close() {
            self.dialog = Some(dialog);
        } else if self.elsewhere.watched().is_none() {
            self.focus = Some(term_view::terminal_id());
        }
    }
}

fn continued_notice(title: &str) -> String {
    format!("“{title}”已经在 sshr 里继续，可以从左边“运行中”里打开。")
}

/// Shows `message` until the user dismisses it.
fn dismissible(ui: &mut Ui, message: &mut Option<String>, is_error: bool) {
    let Some(text) = message.clone() else { return };
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("知道了").clicked() {
                *message = None;
            }
            message_box(ui, &text, None, is_error);
        });
    });
}

/// Question with two buttons; `Some(true)` when confirmed, which takes `ready`.
fn confirm(ui: &mut Ui, text: &str, yes: &str, ready: bool) -> Option<bool> {
    ui.set_width(380.0);
    ui.label(text);
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        let yes = primary_button(ui, yes, ready).clicked();
        let no = secondary_button(ui, "取消", true).clicked();
        (yes || no).then_some(yes)
    })
    .inner
}

/// Removes a press of Enter without modifiers, so that the text field does
/// not see it.
fn take_plain_enter(input: &mut egui::InputState) -> bool {
    let is_enter = |event: &Event| matches!(event, Event::Key { key: Key::Enter, pressed: true, modifiers, .. } if modifiers.is_none());
    let count = input.events.len();
    input.events.retain(|event| !is_enter(event));
    input.events.len() < count
}

fn draft_id() -> egui::Id {
    egui::Id::unique("draft")
}

fn password_id() -> egui::Id {
    egui::Id::unique("password")
}

#[cfg(test)]
mod tests;
