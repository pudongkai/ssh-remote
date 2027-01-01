//! Claude sessions that run elsewhere on the host: what is known about them,
//! and the page of the session window that shows the progress of one.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egui::{vec2, Align, FontId, Frame, Label, Layout, Margin, Rect, RichText, ScrollArea, Ui};
use sshr_proto::term::client::{running_here, supports_external, ProgressLog, TAKE_OVER_WAIT};
use sshr_proto::term::{ExternalProcess, ExternalSession, ProgressItem, ProgressKind, ProgressState, SessionInfo};
use sshr_proto::time::now_ms;
use sshr_proto::TermMessage;

use super::list::{age, external_detail};
use crate::theme::{palette, title_font};
use crate::widgets::{primary_button, secondary_button};

/// What the progress is, for users who expect a terminal.
pub const READ_ONLY_NOTE: &str = "只读进度，不是原终端画面；回复写完一段才会出现。";

/// How often the ages on the page are brought up to date.
const AGE_REFRESH: Duration = Duration::from_secs(30);

/// Explains a page without new content; `None` while it is live.
pub fn state_note(state: Option<ProgressState>) -> Option<&'static str> {
    match state {
        None => Some("正在读取进度…"),
        Some(ProgressState::Live) => None,
        Some(ProgressState::NoRecord) => Some("还没有对话内容，有了会自动显示。"),
        Some(ProgressState::Unreadable) => Some("读不出这个会话的对话记录，可能是那边的 Claude Code 换了格式。"),
        Some(ProgressState::Ended) => {
            Some("这个会话在原来的位置已经结束，内容不再更新。想接着对话，可以从历史会话里恢复。")
        }
    }
}

/// Drops what the host started just now from the sessions elsewhere. It does
/// so only once nothing else uses the Claude session, and its next list can
/// take a moment.
pub fn remove_created(sessions: &mut Vec<ExternalSession>, info: &SessionInfo) {
    sessions.retain(|s| Some(&s.claude_session_id) != info.claude_session_id.as_ref());
}

/// What the user asked for on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageAction {
    /// To be confirmed first.
    TakeOver(ExternalProcess),
    OpenSession(u64),
}

/// A `TakeOver` the host has not answered.
struct TakingOver {
    claude_session_id: String,
    process: ExternalProcess,
    /// The connection that would have brought the answer is gone.
    lost: bool,
    /// When to stop looking for the session in the lists of a new connection.
    give_up_at: Option<Instant>,
}

#[derive(Default)]
pub struct Elsewhere {
    sessions: Vec<ExternalSession>,
    page: Option<Page>,
    taking_over: Option<TakingOver>,
}

impl Elsewhere {
    pub fn sessions(&self) -> &[ExternalSession] {
        &self.sessions
    }

    pub fn session(&self, process: ExternalProcess) -> Option<&ExternalSession> {
        self.sessions.iter().find(|s| s.process == process)
    }

    /// The process that uses this Claude session.
    pub fn process_of(&self, claude_session_id: &str) -> Option<ExternalProcess> {
        self.sessions.iter().find(|s| s.claude_session_id == claude_session_id).map(|s| s.process)
    }

    /// The process whose progress is shown.
    pub fn watched(&self) -> Option<ExternalProcess> {
        self.page.as_ref().map(|page| page.session.process)
    }

    /// Returns the request that continues the page if the connection does not
    /// do so by itself.
    pub fn on_connected(&mut self, host_version: &str) -> Option<TermMessage> {
        if !supports_external(host_version) {
            self.sessions.clear();
            self.page = None;
            return None;
        }
        let page = self.page.as_mut().filter(|page| page.forgotten)?;
        page.forgotten = false;
        Some(TermMessage::OpenProgress { process: page.session.process })
    }

    /// The next connection starts from scratch instead of following up on
    /// this one.
    pub fn on_connection_replaced(&mut self) {
        if let Some(page) = &mut self.page {
            page.forgotten = true;
        }
    }

    pub fn on_disconnected(&mut self) {
        if let Some(taking_over) = &mut self.taking_over {
            taking_over.lost = true;
            taking_over.give_up_at = None;
        }
    }

    /// Returns whether a process has gone, whose conversation belongs to the
    /// history now.
    pub fn on_list(&mut self, sessions: Vec<ExternalSession>) -> bool {
        let before = std::mem::replace(&mut self.sessions, sessions);
        let current = self.watched().and_then(|process| self.session(process)).cloned();
        if let (Some(session), Some(page)) = (current, &mut self.page) {
            page.session = session;
        }
        before.iter().any(|s| self.session(s.process).is_none())
    }

    pub fn on_progress(&mut self, msg: &TermMessage) {
        if let Some(page) = &mut self.page {
            page.on_progress(msg);
        }
    }

    /// Returns the process that was taken over if `info` continues it.
    pub fn on_created(&mut self, info: &SessionInfo) -> Option<ExternalProcess> {
        remove_created(&mut self.sessions, info);
        self.end_taking_over(info.claude_session_id.as_deref())
    }

    /// Returns whether the failure belongs to a request of this window.
    pub fn on_take_over_failed(&mut self, claude_session_id: &str) -> bool {
        self.end_taking_over(Some(claude_session_id)).is_some()
    }

    fn end_taking_over(&mut self, claude_session_id: Option<&str>) -> Option<ExternalProcess> {
        self.taking_over.take_if(|t| Some(t.claude_session_id.as_str()) == claude_session_id).map(|t| t.process)
    }

    /// Looks for the session of a `TakeOver` whose answer was lost in the
    /// list of a new connection. Returns it with the process it replaces.
    pub fn take_continued(&mut self, sessions: &[SessionInfo], now: Instant) -> Option<(ExternalProcess, SessionInfo)> {
        let waiting = self.taking_over.as_mut().filter(|t| t.lost)?;
        waiting.give_up_at.get_or_insert(now + TAKE_OVER_WAIT);
        let info = running_here(sessions, &waiting.claude_session_id)?.clone();
        self.taking_over.take().map(|t| (t.process, info))
    }

    /// When `give_up` has to be called.
    pub fn give_up_at(&self) -> Option<Instant> {
        self.taking_over.as_ref().and_then(|t| t.give_up_at)
    }

    /// Ends a search that took too long; returns its Claude session.
    pub fn give_up(&mut self, now: Instant) -> Option<String> {
        self.taking_over.take_if(|t| t.give_up_at.is_some_and(|at| at <= now)).map(|t| t.claude_session_id)
    }

    /// The user starts this Claude session again instead of waiting for the
    /// lost answer.
    pub fn stop_searching(&mut self, claude_session_id: &str) {
        self.taking_over.take_if(|t| t.lost && t.claude_session_id == claude_session_id);
    }

    /// Shows the progress of a listed process; returns the request for it.
    pub fn open(&mut self, process: ExternalProcess) -> Option<TermMessage> {
        if self.watched() == Some(process) {
            return None;
        }
        self.page = Some(Page::new(self.session(process)?.clone()));
        Some(TermMessage::OpenProgress { process })
    }

    /// Leaves the page; returns the request that ends its updates.
    pub fn close(&mut self) -> Option<TermMessage> {
        self.page.take().map(|_| TermMessage::CloseProgress)
    }

    /// The session if it can be taken over now.
    pub fn ready_for_take_over(&self, process: ExternalProcess) -> Option<&ExternalSession> {
        self.session(process).filter(|s| s.take_over_blocked.is_none() && self.taking_over.is_none())
    }

    /// Asks the host to end `process` and go on here, at this size.
    pub fn take_over(&mut self, process: ExternalProcess, (cols, rows): (u16, u16)) -> Option<TermMessage> {
        let claude_session_id = self.ready_for_take_over(process)?.claude_session_id.clone();
        tracing::info!(pid = process.pid, started_at = process.started_at, claude_session_id, cols, rows, "taking a session over");
        self.taking_over = Some(TakingOver { claude_session_id: claude_session_id.clone(), process, lost: false, give_up_at: None });
        Some(TermMessage::TakeOver { claude_session_id, process, cols, rows })
    }

    /// Title and details of the session on the page.
    pub fn heading(&self, home: &str) -> Option<(String, String)> {
        let session = &self.page.as_ref()?.session;
        Some((session.title.clone(), external_detail(session, &self.sessions, home)))
    }

    /// Explains the page and offers what can be done with the session.
    pub fn show_header(&self, ui: &mut Ui, connected: bool) -> Option<PageAction> {
        let page = self.page.as_ref()?;
        let (p, process) = (palette(ui), page.session.process);
        let note = |ui: &mut Ui, text: &str, color| ui.add(Label::new(RichText::new(text).size(12.5).color(color)).wrap());
        let source = page.session.source_label();
        note(ui, &format!("这个会话在被控端的“{source}”里运行，不是在 sshr 里打开的。这里是{READ_ONLY_NOTE}"), p.muted);
        let ending = self.taking_over.as_ref().filter(|t| t.process == process);
        if let Some(text) = state_note(page.log.state()).filter(|_| ending.is_none()) {
            note(ui, text, p.orange);
        }
        if let Some(taking_over) = ending {
            let text = if taking_over.lost {
                "连接断开过，还不知道结果。重新连上后，会话出现就自动在这里打开，最多等 30 秒。"
            } else {
                "等它退出后，会自动在这里打开会话，最多等十几秒。"
            };
            ui.horizontal(|ui| {
                primary_button(ui, "正在结束原来的 claude…", false);
                note(ui, text, p.muted);
            });
            return None;
        }
        // Gone from the list: nothing can be done with it any more.
        let session = self.session(process)?;
        let mut action = None;
        ui.horizontal(|ui| match &session.take_over_blocked {
            Some(reason) => {
                if let Some(id) = session.active_session {
                    if secondary_button(ui, "打开 sshr 里的会话", connected).clicked() {
                        action = Some(PageAction::OpenSession(id));
                    }
                }
                note(ui, &format!("不能在这里继续：{reason}"), p.orange);
            }
            None => {
                let ready = connected && self.taking_over.is_none();
                if primary_button(ui, "继续会话", ready).clicked() {
                    action = Some(PageAction::TakeOver(process));
                }
                let text = "想在这里接着操作就点它：会结束那边的 claude 和它启动的任务，再在 sshr 里接着同一段对话。点了会先让你确认。";
                note(ui, text, p.muted);
            }
        });
        action
    }

    pub fn show_progress(&mut self, ui: &mut Ui, font_size: f32) {
        if let Some(page) = &mut self.page {
            page.show(ui, font_size);
        }
    }
}

/// Progress of one process and how it is scrolled.
struct Page {
    /// As last listed.
    session: ExternalSession,
    log: ProgressLog,
    /// The connection does not know that this page is open.
    forgotten: bool,
    /// Number of entries that were removed from the front of `log`, which
    /// gives each entry a lasting id.
    removed: usize,
    /// Heights of the first entries of `log` in this `layout`; the others were
    /// not drawn yet.
    heights: VecDeque<f32>,
    /// Width and font size.
    layout: (f32, f32),
    /// Height that vanished above the visible part since it was drawn.
    vanished: f32,
    offset: f32,
    at_end: bool,
}

/// Space between two entries.
const GAP: f32 = 10.0;

impl Page {
    fn new(session: ExternalSession) -> Page {
        Page {
            log: ProgressLog::new(session.process),
            session,
            forgotten: false,
            removed: 0,
            heights: VecDeque::new(),
            layout: (0.0, 0.0),
            vanished: 0.0,
            offset: 0.0,
            at_end: true,
        }
    }

    fn on_progress(&mut self, msg: &TermMessage) {
        let before = self.log.items().len();
        let Some(change) = self.log.apply(msg) else { return };
        if change.cleared {
            self.removed += before;
            self.heights.clear();
        }
        self.removed += change.dropped;
        let gone = self.heights.drain(..change.dropped.min(self.heights.len()));
        self.vanished += gone.map(|height| height + GAP).sum::<f32>();
    }

    fn show(&mut self, ui: &mut Ui, font_size: f32) {
        ui.ctx().request_repaint_after(AGE_REFRESH);
        let ExternalProcess { pid, started_at } = self.session.process;
        let mut area = ScrollArea::vertical().id_salt(("progress", pid, started_at)).auto_shrink(false).stick_to_bottom(true);
        let vanished = std::mem::take(&mut self.vanished);
        if vanished > 0.0 && !self.at_end {
            area = area.vertical_scroll_offset((self.offset - vanished).max(0.0));
        }
        let shown = area.show(ui, |ui| self.show_items(ui, font_size));
        self.offset = shown.state.clamped_offset().y;
        self.at_end = self.offset + shown.inner_rect.height() >= shown.content_size.y - 1.0;
    }

    /// Draws the visible entries and leaves room for the others.
    fn show_items(&mut self, ui: &mut Ui, font_size: f32) {
        ui.spacing_mut().item_spacing.y = GAP;
        let width = ui.available_width();
        if self.layout != (width, font_size) {
            self.layout = (width, font_size);
            self.heights.clear();
        }
        let now = now_ms() / 1000;
        for (index, item) in self.log.items().iter().enumerate() {
            let known = self.heights.get(index).map(|&height| vec2(width, height));
            if let Some(size) = known.filter(|&size| !ui.is_rect_visible(Rect::from_min_size(ui.cursor().min, size))) {
                ui.allocate_space(size);
                continue;
            }
            let height = ui.push_id(self.removed + index, |ui| show_item(ui, item, font_size, now)).response.rect.height();
            match self.heights.get_mut(index) {
                Some(known) => *known = height,
                None => self.heights.push_back(height),
            }
        }
        ui.add_space(GAP);
    }
}

fn show_item(ui: &mut Ui, item: &ProgressItem, font_size: f32, now: u64) {
    let p = palette(ui);
    ui.spacing_mut().item_spacing.y = 3.0;
    let text = |ui: &mut Ui, text: RichText| ui.add(Label::new(text).wrap().selectable(true));
    let caption = |ui: &mut Ui, who: &str, color| {
        let when = if item.at == 0 { String::new() } else { format!(" · {}", age(now.saturating_sub(item.at))) };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.label(RichText::new(who).font(title_font(ui.ctx(), 12.0)).color(color));
            ui.label(RichText::new(when).size(11.5).color(p.muted));
        });
    };
    match item.kind {
        ProgressKind::User => {
            Frame::new().fill(p.hover).corner_radius(8).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                caption(ui, "用户", p.text);
                text(ui, RichText::new(&item.text).size(font_size + 1.0).color(p.text));
            });
        }
        ProgressKind::Assistant => {
            caption(ui, "Claude", p.accent);
            text(ui, RichText::new(&item.text).size(font_size + 1.0).color(p.text));
        }
        ProgressKind::Tool => {
            text(ui, RichText::new(format!("工具  {}", item.text)).font(FontId::monospace(font_size - 1.0)).color(p.muted));
        }
        ProgressKind::ToolError => {
            text(ui, RichText::new(format!("工具出错  {}", item.text)).font(FontId::monospace(font_size - 1.0)).color(p.red));
        }
        ProgressKind::Notice => {
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                text(ui, RichText::new(&item.text).size(12.0).color(p.muted))
            });
        }
    }
}
