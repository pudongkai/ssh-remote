//! The session list on the left of the session window.

use std::time::{SystemTime, UNIX_EPOCH};

use egui::text::{LayoutJob, TextWrapping};
use egui::{pos2, vec2, Align2, Color32, CursorIcon, FontId, Rect, RichText, ScrollArea, Sense, Ui};
use sshr_proto::term::client::session_of;
use sshr_proto::term::{ExternalProcess, ExternalSession, ExternalStatus, HistoryItem, SessionInfo, SessionKind, SessionState};

use crate::theme::{palette, title_font};
use crate::widgets::{primary_button, secondary_button};

const ROW_HEIGHT: f32 = 46.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListAction {
    Open(u64),
    Close(u64),
    /// Show the progress of a session that runs elsewhere.
    Watch(ExternalProcess),
    /// Continue a past Claude conversation.
    Resume(HistoryItem),
    NewClaude,
    NewShell,
    Refresh,
}

pub struct SessionList<'a> {
    pub sessions: &'a [SessionInfo],
    /// Claude sessions that run elsewhere on the host.
    pub external: &'a [ExternalSession],
    pub history: &'a [HistoryItem],
    pub home: &'a str,
    pub shown: Option<u64>,
    pub watched: Option<ExternalProcess>,
    /// Without a connection nothing can be opened.
    pub connected: bool,
}

impl SessionList<'_> {
    pub fn show(&self, ui: &mut Ui) -> Option<ListAction> {
        let mut action = None;
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if primary_button(ui, "新建 Claude 会话", self.connected).clicked() {
                action = Some(ListAction::NewClaude);
            }
            if secondary_button(ui, "新建终端", self.connected).clicked() {
                action = Some(ListAction::NewShell);
            }
        });
        ui.add_space(4.0);
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let (running, finished): (Vec<_>, Vec<_>) = self.sessions.iter().rev().partition(|s| s.state == SessionState::Running);
            action = self.session_rows(ui, "运行中", &running).or(action.take());
            if running.is_empty() {
                small_text(ui, "还没有会话");
            }
            if !self.external.is_empty() {
                action = self.external_rows(ui).or(action.take());
            }
            if !finished.is_empty() {
                action = self.session_rows(ui, "已结束", &finished).or(action.take());
            }
            action = self.history_rows(ui).or(action.take());
            ui.add_space(12.0);
        });
        action
    }

    fn session_rows(&self, ui: &mut Ui, title: &str, sessions: &[&SessionInfo]) -> Option<ListAction> {
        ui.add_space(10.0);
        group_title(ui, title);
        // Every row has to be drawn, also after the clicked one.
        sessions.iter().fold(None, |action, session| self.session_row(ui, session).or(action))
    }

    fn session_row(&self, ui: &mut Ui, session: &SessionInfo) -> Option<ListAction> {
        let running = session.state == SessionState::Running;
        let p = palette(ui);
        let row = Row {
            title: &session.title,
            detail: format!("{} · {}", kind_name(session.kind), shorten(&session.cwd, self.home)),
            dot: Some(if running { p.green } else { p.muted }),
            selected: self.shown == Some(session.id),
            enabled: self.connected,
            close_hint: Some(if running { "结束并关闭会话" } else { "从列表中移除" }),
        };
        match row.show(ui)? {
            RowClick::Open => Some(ListAction::Open(session.id)),
            RowClick::Close => Some(ListAction::Close(session.id)),
        }
    }

    fn external_rows(&self, ui: &mut Ui) -> Option<ListAction> {
        let mut action = None;
        ui.add_space(10.0);
        group_title(ui, "其他位置运行中");
        small_text(ui, "不是在 sshr 里打开的，点开看进度");
        for session in self.external {
            let p = palette(ui);
            let row = Row {
                title: &session.title,
                detail: external_detail(session, self.external, self.home),
                dot: Some(match session.status {
                    ExternalStatus::Busy | ExternalStatus::Idle => p.green,
                    ExternalStatus::Waiting => p.orange,
                    ExternalStatus::Unknown => p.muted,
                }),
                selected: self.watched == Some(session.process),
                enabled: self.connected,
                close_hint: None,
            };
            if row.show(ui).is_some() {
                action = Some(ListAction::Watch(session.process));
            }
        }
        action
    }

    fn history_rows(&self, ui: &mut Ui) -> Option<ListAction> {
        let mut action = None;
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            group_title(ui, "Claude 历史会话");
            if ui.add_enabled(self.connected, egui::Link::new(RichText::new("刷新").size(12.0))).clicked() {
                action = Some(ListAction::Refresh);
            }
        });
        if self.history.is_empty() {
            small_text(ui, if self.external.is_empty() { "最近 30 天没有记录" } else { "最近 30 天没有其他记录" });
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        for item in self.history {
            let running = session_of(item, self.sessions).is_some();
            let parts = [
                running.then(|| "运行中".to_string()),
                Some(age(now.saturating_sub(item.updated_at))),
                Some(shorten(&item.cwd, self.home)),
            ];
            let row = Row {
                title: &item.title,
                detail: parts.into_iter().flatten().collect::<Vec<_>>().join(" · "),
                dot: running.then(|| palette(ui).green),
                selected: false,
                enabled: self.connected,
                close_hint: None,
            };
            if row.show(ui).is_some() {
                action = Some(ListAction::Resume(item.clone()));
            }
        }
        action
    }
}

fn group_title(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).font(title_font(ui.ctx(), 12.0)).color(palette(ui).muted));
}

fn small_text(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(palette(ui).muted));
}

/// Where a session elsewhere runs, what it does and its directory. `all` is
/// the complete list it is from.
pub fn external_detail(session: &ExternalSession, all: &[ExternalSession], home: &str) -> String {
    let parts = [
        Some(session.source_label().to_string()),
        session.status_label().map(String::from),
        session.shared_label(all),
        Some(shorten(&session.cwd, home)),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

enum RowClick {
    Open,
    Close,
}

struct Row<'a> {
    title: &'a str,
    detail: String,
    dot: Option<Color32>,
    selected: bool,
    enabled: bool,
    /// Tooltip of the close button; none hides the button.
    close_hint: Option<&'a str>,
}

impl Row<'_> {
    fn show(&self, ui: &mut Ui) -> Option<RowClick> {
        let p = palette(ui);
        let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
        let close_rect = Rect::from_center_size(pos2(rect.right() - 14.0, rect.center().y), vec2(22.0, 22.0));
        let close = self.close_hint.map(|hint| ui.interact(close_rect, row.id.with("close"), Sense::click()).on_hover_text(hint));
        let hovered = row.hovered() || close.as_ref().is_some_and(|c| c.hovered());
        if self.selected || hovered {
            ui.painter().rect_filled(rect, 8, if self.selected { p.hover } else { p.subtle });
        }
        let left = rect.left() + 10.0;
        if let Some(color) = self.dot {
            ui.painter().circle_filled(pos2(left + 3.0, rect.top() + 16.0), 3.5, color);
        }
        let text_left = if self.dot.is_some() { left + 13.0 } else { left };
        let show_close = hovered && self.enabled && close.is_some();
        let width = rect.right() - text_left - if show_close { 30.0 } else { 8.0 };
        let line = |text: &str, size: f32, color: Color32, y: f32| {
            let mut job = LayoutJob::simple_singleline(text.to_string(), FontId::proportional(size), color);
            job.wrap = TextWrapping::truncate_at_width(width);
            let galley = ui.painter().layout_job(job);
            ui.painter().galley(pos2(text_left, y - galley.size().y / 2.0), galley, color);
        };
        line(self.title, 13.5, if self.enabled { p.text } else { p.muted }, rect.top() + 16.0);
        line(&self.detail, 11.5, p.muted, rect.top() + 33.0);
        if let Some(close) = close.filter(|_| show_close) {
            let color = if close.hovered() { p.red } else { p.muted };
            ui.painter().text(close_rect.center(), Align2::CENTER_CENTER, "×", FontId::proportional(17.0), color);
            if close.clicked() {
                return Some(RowClick::Close);
            }
        }
        (self.enabled && row.on_hover_cursor(CursorIcon::PointingHand).clicked()).then_some(RowClick::Open)
    }
}

pub fn kind_name(kind: SessionKind) -> &'static str {
    match kind {
        SessionKind::Claude => "Claude",
        SessionKind::Shell => "终端",
    }
}

/// `path` with the home directory written as `~`.
pub fn shorten(path: &str, home: &str) -> String {
    match path.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// How long ago something happened.
pub fn age(seconds: u64) -> String {
    match seconds {
        0..60 => "刚刚".into(),
        60..3600 => format!("{} 分钟前", seconds / 60),
        3600..86_400 => format!("{} 小时前", seconds / 3600),
        _ => format!("{} 天前", seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_ages() {
        assert_eq!(shorten("/Users/me/demo", "/Users/me"), "~/demo");
        assert_eq!(shorten("/Users/mellow", "/Users/me"), "/Users/mellow");
        assert_eq!(shorten("/tmp", ""), "/tmp");
        assert_eq!((age(5), age(125), age(7200), age(200_000)), ("刚刚".into(), "2 分钟前".into(), "2 小时前".into(), "2 天前".into()));
    }
}
