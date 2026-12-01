//! Home window content: connect to another Mac, default video settings, and
//! whether this Mac can be controlled. Drawing returns the user's actions;
//! the event loop carries them out and reports back through the pub fields.

use egui::{Align, Color32, Frame, Layout, Margin, RichText, TextEdit, Ui};
use sshr_proto::Quality;

use crate::host_service::{HostOp, HostStatus, SettingsPane};
use crate::launcher::validate_target;
use crate::menu::{quality_label, FPS_CHOICES};
use crate::prefs::Prefs;
use crate::theme::{palette, title_font};
use crate::widgets::{card, host_row, message_box, primary_button, secondary_button, segmented, status_row, RowClick};

/// Width of the label column in the settings card.
const LABEL_WIDTH: f32 = 48.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeAction {
    Connect(String),
    Disconnect,
    Forget(String),
    /// Default quality or frame rate changed; `prefs` holds the new values.
    DefaultsChanged,
    Host(HostOp),
    OpenSettings(SettingsPane),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Idle,
    Connecting(String),
    Connected(String),
    Disconnecting,
}

/// A line of feedback under a section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub error: bool,
    pub text: String,
    /// Longer explanation, shown collapsed under the text.
    pub detail: Option<String>,
}

impl Note {
    pub fn info(text: impl Into<String>) -> Note {
        Note { error: false, text: text.into(), detail: None }
    }

    pub fn error(text: impl Into<String>) -> Note {
        Note { error: true, text: text.into(), detail: None }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Note {
        self.detail = Some(detail.into());
        self
    }

    fn show(&self, ui: &mut Ui) {
        message_box(ui, &self.text, self.detail.as_deref(), self.error);
    }
}

pub struct HomeUi {
    pub prefs: Prefs,
    target: String,
    pub conn: ConnState,
    pub conn_note: Option<Note>,
    /// `None` until the first status query returns.
    pub host: Option<HostStatus>,
    pub host_busy: bool,
    pub host_note: Option<Note>,
}

impl HomeUi {
    pub fn new(prefs: Prefs) -> HomeUi {
        let target = prefs.recent.first().cloned().unwrap_or_default();
        HomeUi { prefs, target, conn: ConnState::Idle, conn_note: None, host: None, host_busy: false, host_note: None }
    }

    pub fn show(&mut self, ui: &mut Ui) -> Vec<HomeAction> {
        let mut actions = Vec::new();
        egui::ScrollArea::vertical().show(ui, |ui| {
            Frame::new().inner_margin(Margin { left: 20, right: 20, top: 14, bottom: 4 }).show(ui, |ui| {
                header(ui);
                card(ui, "连接到 Mac", None, |ui| self.connect_card(ui, &mut actions));
                card(ui, "画质与帧率", None, |ui| self.defaults_card(ui, &mut actions));
                let badge = self.host_badge(ui);
                card(ui, "本机被控", Some(badge), |ui| self.host_card(ui, &mut actions));
            });
        });
        actions
    }

    fn connect_card(&mut self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        let idle = self.conn == ConnState::Idle;
        ui.horizontal(|ui| {
            let field = TextEdit::singleline(&mut self.target)
                .hint_text("user@host 或 ~/.ssh/config 里的 Host 别名")
                .font(egui::FontId::proportional(15.0))
                .margin(Margin::symmetric(10, 7))
                .desired_width(ui.available_width() - 84.0);
            let field = ui.add_enabled(idle, field);
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if primary_button(ui, "连接", idle).clicked() || (idle && entered) {
                self.request_connect(self.target.clone(), actions);
            }
        });
        self.connection_status(ui, actions);
        if let Some(note) = &self.conn_note {
            ui.add_space(2.0);
            note.show(ui);
        }
        self.recent_list(ui, idle, actions);
    }

    fn connection_status(&self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        let p = palette(ui);
        match &self.conn {
            ConnState::Idle => {}
            ConnState::Connecting(t) => busy_line(ui, &format!("正在连接 {t}…")),
            ConnState::Disconnecting => busy_line(ui, "正在断开…"),
            ConnState::Connected(t) => {
                Frame::new()
                    .fill(p.green.gamma_multiply(0.1))
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::Sides::new().height(30.0).show(
                            ui,
                            |ui| {
                                ui.label(RichText::new(format!("● 已连接 {t}")).color(p.green));
                                ui.label(RichText::new("画面在另一个窗口").weak().size(13.0));
                            },
                            |ui| {
                                if ui.button("断开").clicked() {
                                    actions.push(HomeAction::Disconnect);
                                }
                            },
                        );
                    });
            }
        }
    }

    fn recent_list(&mut self, ui: &mut Ui, idle: bool, actions: &mut Vec<HomeAction>) {
        if self.prefs.recent.is_empty() {
            return;
        }
        ui.add_space(8.0);
        ui.label(RichText::new("最近连接").weak().size(12.0));
        ui.spacing_mut().item_spacing.y = 2.0;
        for target in self.prefs.recent.clone() {
            match host_row(ui, &target, idle) {
                RowClick::Open => {
                    self.target = target.clone();
                    self.request_connect(target, actions);
                }
                RowClick::Remove => actions.push(HomeAction::Forget(target)),
                RowClick::None => {}
            }
        }
    }

    fn request_connect(&mut self, input: String, actions: &mut Vec<HomeAction>) {
        match validate_target(&input) {
            Ok(target) => {
                self.conn_note = None;
                actions.push(HomeAction::Connect(target));
            }
            Err(problem) => self.conn_note = Some(Note::error(problem)),
        }
    }

    fn defaults_card(&mut self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        let qualities: Vec<_> = Quality::ALL.into_iter().map(|q| (q, quality_label(q).to_string())).collect();
        let frame_rates: Vec<_> = FPS_CHOICES.into_iter().map(|f| (f, format!("{f} fps"))).collect();
        let mut changed = false;
        setting_row(ui, "画质", |ui| {
            changed |= segmented(ui, &mut self.prefs.quality, &qualities);
            ui.label(RichText::new(quality_hint(self.prefs.quality)).weak().size(12.0));
        });
        setting_row(ui, "帧率", |ui| changed |= segmented(ui, &mut self.prefs.fps, &frame_rates));
        ui.add_space(2.0);
        ui.label(RichText::new("新连接使用这里的设置；连接中可在菜单栏“设置”里临时切换。").weak().size(12.0));
        if changed {
            actions.push(HomeAction::DefaultsChanged);
        }
    }

    fn host_badge(&self, ui: &Ui) -> (&'static str, Color32) {
        let p = palette(ui);
        match self.host {
            None => ("检查中", p.muted),
            Some(s) if !s.running => ("未启用", p.muted),
            Some(s) if s.screen && s.accessibility && s.remote_login => ("可被控制", p.green),
            Some(_) => ("未就绪", p.orange),
        }
    }

    fn host_card(&mut self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        match self.host {
            None => busy_line(ui, "正在检查…"),
            Some(status) => host_status_rows(ui, status, actions),
        }
        ui.add_space(6.0);
        let running = self.host.is_some_and(|s| s.running);
        let ready = !self.host_busy;
        ui.horizontal(|ui| {
            let clicked = if running {
                secondary_button(ui, "重启被控服务", ready).clicked()
            } else {
                primary_button(ui, "启用被控", ready).clicked()
            };
            if clicked {
                actions.push(HomeAction::Host(HostOp::Enable));
            }
            if running && secondary_button(ui, "停止被控", ready).clicked() {
                actions.push(HomeAction::Host(HostOp::Disable));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.host_busy {
                    ui.spinner();
                } else if ui.link(RichText::new("刷新状态").size(13.0)).clicked() {
                    actions.push(HomeAction::Host(HostOp::Refresh));
                }
            });
        });
        if let Some(note) = &self.host_note {
            ui.add_space(2.0);
            note.show(ui);
        }
    }
}

fn header(ui: &mut Ui) {
    ui.label(RichText::new("SSH Remote").font(title_font(ui.ctx(), 24.0)));
    ui.label(RichText::new("通过 SSH 查看和控制另一台 Mac，或让别人控制这台 Mac。").weak());
    ui.add_space(8.0);
}

fn host_status_rows(ui: &mut Ui, s: HostStatus, actions: &mut Vec<HomeAction>) {
    let fix = Some("打开系统设置");
    status_row(ui, "后台服务", s.running, ("运行中", "未运行"), None);
    if status_row(ui, "录屏与系统录音", s.screen, ("已允许", "未允许"), fix) {
        actions.push(HomeAction::OpenSettings(SettingsPane::ScreenRecording));
    }
    if status_row(ui, "辅助功能", s.accessibility, ("已允许", "未允许"), fix) {
        actions.push(HomeAction::OpenSettings(SettingsPane::Accessibility));
    }
    if status_row(ui, "远程登录（SSH）", s.remote_login, ("已开启", "未开启"), fix) {
        actions.push(HomeAction::OpenSettings(SettingsPane::RemoteLogin));
    }
}

/// A label column followed by the row's content. The label is painted on the
/// content's centre line, since a row only centres within its default height.
fn setting_row(ui: &mut Ui, label: &str, content: impl FnOnce(&mut Ui)) {
    let row = ui.horizontal(|ui| {
        ui.add_space(LABEL_WIDTH);
        content(ui);
    });
    let rect = row.response.rect;
    let color = ui.visuals().text_color();
    ui.painter().text(egui::pos2(rect.left(), rect.center().y), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(14.0), color);
}

fn busy_line(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(RichText::new(text).weak());
    });
}

fn quality_hint(quality: Quality) -> &'static str {
    match quality {
        Quality::Standard => "最宽 1920 像素，最省带宽",
        Quality::High => "最宽 2560 像素",
        Quality::Original => "原始分辨率，最清晰",
    }
}
