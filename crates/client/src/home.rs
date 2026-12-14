//! Home window content: connect to another computer, default video settings,
//! and whether this computer can be controlled. Drawing returns the user's actions;
//! the event loop carries them out and reports back through the pub fields.

use egui::{vec2, Color32, Frame, Margin, RichText, TextEdit, Ui};
use sshr_proto::Quality;

use crate::cli::RemoteOs;
use crate::host_service::{HostOp, HostStatus, SettingsPane};
use crate::keychain;
use crate::launcher::validate_target;
use crate::menu::{quality_label, FPS_CHOICES};
use crate::banner::banner;
use crate::prefs::Prefs;
use crate::theme::{brand, palette};
use crate::widgets::{
    divider, footnote, host_row, message_box, primary_button, row, row_title, row_with_height, secondary_button, section, section_gap,
    segmented, status_dot, status_row, RowClick, CONTROL_HEIGHT, TALL_ROW_HEIGHT,
};

/// Under the default video settings: they also apply to the current connection.
const DEFAULTS_NOTE: &str = if cfg!(target_os = "macos") {
    "新连接使用这里的设置，连接中修改也会立即应用到当前连接；菜单栏“设置”只改当前连接。"
} else {
    "新连接使用这里的设置，连接中修改也会立即应用到当前连接。"
};

/// Width of the column right of the text fields: the connect button and the
/// remember-password checkbox.
const SIDE_WIDTH: f32 = 92.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeAction {
    /// `password` is what was typed (none means try the keychain);
    /// `remember` saves it to the keychain once the login succeeds.
    Connect { target: String, password: Option<String>, remember: bool },
    Disconnect,
    Forget(String),
    /// Default quality or frame rate changed; `prefs` holds the new values,
    /// which also apply to the current connection.
    DefaultsChanged,
    /// Swapping Ctrl and Cmd/Win was turned on or off for `target`; `prefs` already holds it.
    SwapChanged { target: String, swap: bool },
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
    password: String,
    remember_password: bool,
    /// Move the keyboard focus to the password field on the next frame.
    focus_password: bool,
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
        HomeUi {
            prefs,
            target,
            password: String::new(),
            remember_password: true,
            focus_password: false,
            conn: ConnState::Idle,
            conn_note: None,
            host: None,
            host_busy: false,
            host_note: None,
        }
    }

    /// After a login failed for lack of a (right) password: puts `target`
    /// back in the field and the cursor in the password field.
    pub fn ask_for_password(&mut self, target: &str) {
        self.target = target.to_string();
        self.password.clear();
        self.focus_password = true;
    }

    pub fn show(&mut self, ui: &mut Ui) -> Vec<HomeAction> {
        let mut actions = Vec::new();
        egui::ScrollArea::vertical().show(ui, |ui| {
            Frame::new().inner_margin(Margin { left: 20, right: 20, top: 16, bottom: 20 }).show(ui, |ui| {
                let (status, dot) = self.banner_status(ui);
                banner(ui, (&status, dot));
                ui.add_space(8.0);
                section(ui, "连接其他电脑", None, |ui| self.connect_card(ui, &mut actions));
                self.recent_section(ui, &mut actions);
                section_gap(ui);
                section(ui, "默认画质与帧率", None, |ui| self.defaults_card(ui, &mut actions));
                footnote(ui, DEFAULTS_NOTE);
                section_gap(ui);
                let badge = self.host_badge(ui);
                section(ui, "本机被控", Some(badge), |ui| self.host_card(ui, &mut actions));
                footnote(ui, "启用后，其他电脑可以通过 SSH 查看和控制这台电脑。");
                section_gap(ui);
                ui.vertical_centered(|ui| {
                    let version = concat!("SSHRemote v", env!("CARGO_PKG_VERSION"));
                    ui.label(RichText::new(version).size(12.0).color(palette(ui).muted));
                });
            });
        });
        actions
    }

    fn connect_card(&mut self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        let idle = self.conn == ConnState::Idle;
        ui.add_space(14.0);
        let mut submit = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let field = text_field(&mut self.target, "user@host 或 ~/.ssh/config 里的 Host 别名", ui.available_width() - SIDE_WIDTH - 8.0);
            let field = ui.add_enabled(idle, field);
            submit |= submitted(ui, &field);
            let button = ui.add_sized(vec2(SIDE_WIDTH, CONTROL_HEIGHT), |ui: &mut Ui| primary_button(ui, "连接", idle));
            submit |= button.clicked();
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let field = text_field(&mut self.password, "密码（用密钥登录可不填）", ui.available_width() - SIDE_WIDTH - 8.0).password(true);
            let field = ui.add_enabled(idle, field);
            if std::mem::take(&mut self.focus_password) {
                field.request_focus();
            }
            submit |= submitted(ui, &field);
            ui.add_enabled(idle, egui::Checkbox::new(&mut self.remember_password, RichText::new("记住密码").size(13.0)))
                .on_hover_text(format!("连接成功后把密码存到{}，下次直接使用", keychain::STORE_NAME));
        });
        ui.add_space(8.0);
        self.swap_checkbox(ui, actions);
        if submit && idle {
            let password = Some(std::mem::take(&mut self.password)).filter(|p| !p.is_empty());
            self.request_connect(self.target.clone(), password, actions);
        }
        ui.add_space(14.0);
        self.connection_status(ui, actions);
        if let Some(note) = &self.conn_note {
            note.show(ui);
            ui.add_space(14.0);
        }
    }

    /// Per-target switch for swapping Ctrl and Cmd/Win, for the target in the field.
    fn swap_checkbox(&mut self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        let target = validate_target(&self.target).ok();
        let mut swap = target.as_ref().is_none_or(|t| self.prefs.swap_modifiers(t));
        let label = RichText::new("跨系统时交换 Ctrl 和 Cmd").size(13.0);
        let hint = "Mac 与 Windows 互连时，按自己习惯的 Cmd+C 或 Ctrl+C 复制；按主机分别记住。\
                    需要在被控端用 Control 键（如终端里的 Ctrl+C）时可关掉";
        let response = ui.add_enabled(target.is_some(), egui::Checkbox::new(&mut swap, label)).on_hover_text(hint);
        if let (true, Some(target)) = (response.changed(), target) {
            self.prefs.set_swap_modifiers(&target, swap);
            actions.push(HomeAction::SwapChanged { target, swap });
        }
    }

    fn connection_status(&self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        let p = palette(ui);
        let (text, color, connected) = match &self.conn {
            ConnState::Idle => return,
            ConnState::Connecting(t) => (format!("正在连接 {t}…"), p.orange, false),
            ConnState::Disconnecting => ("正在断开…".to_string(), p.orange, false),
            ConnState::Connected(t) => (format!("已连接 {t}"), p.green, true),
        };
        divider(ui);
        row(
            ui,
            |ui| {
                if !connected {
                    ui.spinner();
                }
                status_dot(ui, &text, color);
                if connected {
                    ui.label(RichText::new("画面在另一个窗口").size(12.0).color(p.muted));
                }
            },
            |ui| {
                if connected && secondary_button(ui, "断开", true).clicked() {
                    actions.push(HomeAction::Disconnect);
                }
            },
        );
    }

    fn recent_section(&mut self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        if self.prefs.recent.is_empty() {
            return;
        }
        section_gap(ui);
        let idle = self.conn == ConnState::Idle;
        section(ui, "最近连接", None, |ui| {
            for (i, target) in self.prefs.recent.clone().into_iter().enumerate() {
                if i > 0 {
                    divider(ui);
                }
                match host_row(ui, &target, system_label(self.prefs.remote_os(&target)), idle) {
                    RowClick::Open => {
                        self.target = target.clone();
                        self.request_connect(target, None, actions);
                    }
                    RowClick::Remove => actions.push(HomeAction::Forget(target)),
                    RowClick::None => {}
                }
            }
        });
    }

    fn request_connect(&mut self, input: String, password: Option<String>, actions: &mut Vec<HomeAction>) {
        match validate_target(&input) {
            Ok(target) => {
                self.conn_note = None;
                actions.push(HomeAction::Connect { target, password, remember: self.remember_password });
            }
            Err(problem) => self.conn_note = Some(Note::error(problem)),
        }
    }

    fn defaults_card(&mut self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        let qualities: Vec<_> = Quality::ALL.into_iter().map(|q| (q, quality_label(q).to_string())).collect();
        let frame_rates: Vec<_> = FPS_CHOICES.into_iter().map(|f| (f, format!("{f} fps"))).collect();
        let mut changed = false;
        let hint = quality_hint(self.prefs.quality);
        row_with_height(ui, TALL_ROW_HEIGHT, |ui| row_title(ui, "画质", Some(hint)), |ui| {
            changed |= segmented(ui, &mut self.prefs.quality, &qualities)
        });
        divider(ui);
        row_with_height(ui, TALL_ROW_HEIGHT, |ui| row_title(ui, "帧率", Some("越高越流畅，占用带宽也越多")), |ui| {
            changed |= segmented(ui, &mut self.prefs.fps, &frame_rates)
        });
        if changed {
            actions.push(HomeAction::DefaultsChanged);
        }
    }

    /// Connection state for the banner pill; the dot uses the icon's cyan when idle.
    fn banner_status(&self, ui: &Ui) -> (String, Color32) {
        let p = palette(ui);
        match &self.conn {
            ConnState::Idle => ("未连接".to_string(), brand::CYAN),
            ConnState::Connecting(_) => ("正在连接".to_string(), p.orange),
            ConnState::Connected(t) => (format!("已连接 {t}"), p.green),
            ConnState::Disconnecting => ("正在断开".to_string(), p.orange),
        }
    }

    fn host_badge(&self, ui: &Ui) -> (&'static str, Color32) {
        let p = palette(ui);
        if cfg!(windows) {
            return ("暂不支持", p.muted);
        }
        match self.host {
            None => ("检查中", p.muted),
            Some(s) if !s.running => ("未启用", p.muted),
            Some(s) if s.screen && s.accessibility && s.remote_login => ("可被控制", p.green),
            Some(_) => ("未就绪", p.orange),
        }
    }

    fn host_card(&mut self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        if cfg!(windows) {
            let text = RichText::new("本机被控将在后续版本提供。").size(13.0).color(palette(ui).muted);
            row(
                ui,
                |ui| {
                    ui.label(text);
                },
                |_| {},
            );
            return;
        }
        match self.host {
            None => row(ui, |ui| busy_line(ui, "正在检查…"), |_| {}),
            Some(status) => host_status_rows(ui, status, actions),
        }
        divider(ui);
        self.host_buttons(ui, actions);
        if let Some(note) = &self.host_note {
            note.show(ui);
            ui.add_space(14.0);
        }
    }

    fn host_buttons(&self, ui: &mut Ui, actions: &mut Vec<HomeAction>) {
        let running = self.host.is_some_and(|s| s.running);
        let ready = !self.host_busy;
        let (mut op, mut refresh) = (None, false);
        row(
            ui,
            |ui| {
                let clicked = if running {
                    secondary_button(ui, "重启被控服务", ready).clicked()
                } else {
                    primary_button(ui, "启用被控", ready).clicked()
                };
                if clicked {
                    op = Some(HostOp::Enable);
                }
                if running && secondary_button(ui, "停止被控", ready).clicked() {
                    op = Some(HostOp::Disable);
                }
            },
            |ui| {
                if self.host_busy {
                    ui.spinner();
                } else {
                    refresh = ui.link(RichText::new("刷新状态").size(13.0)).clicked();
                }
            },
        );
        if refresh {
            op = Some(HostOp::Refresh);
        }
        actions.extend(op.map(HomeAction::Host));
    }
}

/// Single-line field with the height of the buttons next to it.
fn text_field<'a>(text: &'a mut String, hint: &str, width: f32) -> TextEdit<'a> {
    TextEdit::singleline(text)
        .hint_text(hint)
        .font(egui::FontId::proportional(14.0))
        .margin(Margin::symmetric(10, 0))
        .align(egui::Align2::LEFT_CENTER)
        .min_size(vec2(0.0, CONTROL_HEIGHT))
        .desired_width(width)
}

/// Whether Enter was pressed in `field` this frame.
fn submitted(ui: &Ui, field: &egui::Response) -> bool {
    field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
}

fn host_status_rows(ui: &mut Ui, s: HostStatus, actions: &mut Vec<HomeAction>) {
    let fix = Some("打开系统设置");
    status_row(ui, "后台服务", s.running, ("运行中", "未运行"), None);
    divider(ui);
    if status_row(ui, "录屏与系统录音", s.screen, ("已允许", "未允许"), fix) {
        actions.push(HomeAction::OpenSettings(SettingsPane::ScreenRecording));
    }
    divider(ui);
    if status_row(ui, "辅助功能", s.accessibility, ("已允许", "未允许"), fix) {
        actions.push(HomeAction::OpenSettings(SettingsPane::Accessibility));
    }
    divider(ui);
    if status_row(ui, "远程登录（SSH）", s.remote_login, ("已开启", "未开启"), fix) {
        actions.push(HomeAction::OpenSettings(SettingsPane::RemoteLogin));
    }
}

/// Shown next to a recent target whose system is known.
fn system_label(os: RemoteOs) -> Option<&'static str> {
    match os {
        RemoteOs::Macos => Some("Mac"),
        RemoteOs::Windows => Some("Windows"),
        RemoteOs::Auto => None,
    }
}

fn busy_line(ui: &mut Ui, text: &str) {
    ui.spinner();
    ui.label(RichText::new(text).size(13.0).color(palette(ui).muted));
}

fn quality_hint(quality: Quality) -> &'static str {
    match quality {
        Quality::Standard => "最宽 1920 像素，最省带宽",
        Quality::High => "最宽 2560 像素",
        Quality::Original => "原始分辨率，最清晰",
    }
}
