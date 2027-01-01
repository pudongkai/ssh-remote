//! Dialog that picks the project directory of a new Claude session.

use egui::{Key, RichText, ScrollArea, TextEdit, Ui};

use super::list::shorten;
use crate::theme::palette;
use crate::widgets::{message_box, primary_button, secondary_button};

const LIST_HEIGHT: f32 = 260.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogAction {
    /// List the subdirectories of this directory.
    Browse(String),
    Create(String),
    Cancel,
}

/// Subdirectories of `path`.
struct Listing {
    path: String,
    entries: Vec<String>,
}

#[derive(Default)]
pub struct NewClaude {
    path: String,
    recent: Vec<String>,
    /// `None` shows the recent project directories.
    listing: Option<Listing>,
    pub error: Option<String>,
}

impl NewClaude {
    /// Takes the host's answer to a request for directories.
    pub fn on_dirs(&mut self, recent: Vec<String>, path: Option<String>, entries: Vec<String>) {
        self.error = None;
        self.recent = recent;
        if let Some(path) = path {
            self.path = path.clone();
            self.listing = Some(Listing { path, entries });
        }
    }

    /// `ready` tells whether a session can be started now.
    pub fn show(&mut self, ui: &mut Ui, home: &str, ready: bool) -> Option<DialogAction> {
        let mut action = None;
        ui.set_width(460.0);
        ui.label(RichText::new("新建 Claude 会话").size(16.0));
        ui.label(RichText::new("选择被控端上的项目目录，或直接输入路径。").size(12.5).color(palette(ui).muted));
        ui.add_space(6.0);
        let field = ui.add(TextEdit::singleline(&mut self.path).hint_text("~/work/项目").desired_width(f32::INFINITY));
        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        ui.add_space(6.0);
        action = self.directories(ui, home).or(action);
        if let Some(error) = &self.error {
            message_box(ui, error, None, true);
        }
        ui.add_space(8.0);
        let path = self.path.trim().to_string();
        let ready = ready && !path.is_empty();
        ui.horizontal(|ui| {
            if primary_button(ui, "开始", ready).clicked() || (entered && ready) {
                action = Some(DialogAction::Create(path.clone()));
            }
            if secondary_button(ui, "取消", true).clicked() {
                action = Some(DialogAction::Cancel);
            }
            if secondary_button(ui, "浏览子目录", true).clicked() {
                action = Some(DialogAction::Browse(if path.is_empty() { "~".into() } else { path.clone() }));
            }
            if self.listing.is_some() && secondary_button(ui, "最近的项目", true).clicked() {
                self.listing = None;
            }
        });
        action
    }

    /// Recent projects fill in the path; subdirectories are opened.
    fn directories(&mut self, ui: &mut Ui, home: &str) -> Option<DialogAction> {
        let mut action = None;
        ScrollArea::vertical().max_height(LIST_HEIGHT).auto_shrink([false, true]).show(ui, |ui| match &self.listing {
            None => {
                if self.recent.is_empty() {
                    ui.label(RichText::new("没有最近的项目目录").size(12.5).color(palette(ui).muted));
                }
                for dir in &self.recent {
                    if ui.selectable_label(self.path == *dir, shorten(dir, home)).clicked() {
                        self.path = dir.clone();
                    }
                }
            }
            Some(listing) => {
                if let Some(parent) = parent(&listing.path) {
                    if ui.selectable_label(false, "↑ 上一级").clicked() {
                        action = Some(DialogAction::Browse(parent.into()));
                    }
                }
                for name in &listing.entries {
                    if ui.selectable_label(false, name).clicked() {
                        action = Some(DialogAction::Browse(join(&listing.path, name)));
                    }
                }
            }
        });
        action
    }
}

fn parent(path: &str) -> Option<&str> {
    match path.trim_end_matches('/').rsplit_once('/')? {
        ("", _) => Some("/"),
        (parent, _) => Some(parent),
    }
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths() {
        assert_eq!(parent("/Users/me"), Some("/Users"));
        assert_eq!(parent("/Users/"), Some("/"));
        assert_eq!(parent("/"), None);
        assert_eq!(join("/", "tmp"), "/tmp");
        assert_eq!(join("/a", "b"), "/a/b");
    }
}
