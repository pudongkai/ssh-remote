//! Styled building blocks for the home window, drawn with `theme` colours.
//! Sections follow the grouped-list look of macOS System Settings: a small
//! title above a rounded card whose rows are split by hairlines.

use egui::{
    pos2, vec2, Align, Align2, Button, Color32, CursorIcon, FontId, Frame, Layout, Margin, Rect, Response, RichText,
    Sense, Shadow, Stroke, StrokeKind, Ui, UiBuilder, Vec2,
};

use crate::theme::{brand, palette, title_font};

/// Height of a row inside a section card.
pub const ROW_HEIGHT: f32 = 46.0;
/// Height of a row whose title has a second line.
pub const TALL_ROW_HEIGHT: f32 = 58.0;
/// Height shared by buttons and the text field so they line up in a row.
pub const CONTROL_HEIGHT: f32 = 32.0;
const CARD_PADDING_X: i8 = 16;

/// What happened to a host row this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowClick {
    None,
    Open,
    Terminal,
    Remove,
}

/// A titled group: the title (and an optional badge) above a rounded card.
pub fn section(ui: &mut Ui, title: &str, badge_text: Option<(&str, Color32)>, content: impl FnOnce(&mut Ui)) {
    let p = palette(ui);
    ui.horizontal(|ui| {
        ui.set_min_height(22.0);
        ui.add_space(4.0);
        ui.label(RichText::new(title).font(title_font(ui.ctx(), 13.0)).color(p.muted));
        if let Some((text, color)) = badge_text {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| badge(ui, text, color));
        }
    });
    ui.add_space(4.0);
    let shadow_alpha = if ui.visuals().dark_mode { 50 } else { 10 };
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.card_stroke))
        .corner_radius(12)
        .shadow(Shadow { offset: [0, 1], blur: 6, spread: 0, color: Color32::from_black_alpha(shadow_alpha) })
        .inner_margin(Margin::symmetric(CARD_PADDING_X, 0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            content(ui);
        });
}

/// Small explanatory text under a section card.
pub fn footnote(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.add_space(4.0);
        ui.label(RichText::new(text).size(12.0).color(palette(ui).muted));
    });
}

/// Gap between sections.
pub fn section_gap(ui: &mut Ui) {
    ui.add_space(18.0);
}

/// One row of a section card: `left` laid out from the leading edge and
/// `right` from the trailing edge (so its items go right to left), both
/// centred vertically in the row.
pub fn row(ui: &mut Ui, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    row_with_height(ui, ROW_HEIGHT, left, right);
}

pub fn row_with_height(ui: &mut Ui, height: f32, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    for (layout, side) in [
        (Layout::left_to_right(Align::Center), Box::new(left) as Box<dyn FnOnce(&mut Ui)>),
        (Layout::right_to_left(Align::Center), Box::new(right)),
    ] {
        let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(layout));
        child.spacing_mut().item_spacing.x = 8.0;
        side(&mut child);
    }
}

/// A label with an optional smaller muted line under it, painted as one item
/// so the pair centres in a row.
pub fn row_title(ui: &mut Ui, title: &str, subtitle: Option<&str>) {
    let p = palette(ui);
    let painter = ui.painter().clone();
    let title = painter.layout_no_wrap(title.to_string(), FontId::proportional(14.0), p.text);
    let subtitle = subtitle.map(|s| painter.layout_no_wrap(s.to_string(), FontId::proportional(12.0), p.muted));
    let gap = 2.0;
    let sub_size = subtitle.as_ref().map_or(Vec2::ZERO, |g| g.size() + vec2(0.0, gap));
    let size = vec2(title.size().x.max(sub_size.x), title.size().y + sub_size.y);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let title_height = title.size().y;
    painter.galley(rect.min, title, p.text);
    if let Some(subtitle) = subtitle {
        painter.galley(rect.min + vec2(0.0, title_height + gap), subtitle, p.muted);
    }
}

/// Hairline between rows, spanning the card's content width.
pub fn divider(ui: &mut Ui) {
    let p = palette(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.card_stroke));
}

/// Small rounded label on a tint of its own colour.
pub fn badge(ui: &mut Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(color.gamma_multiply(0.14))
        .corner_radius(9)
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| ui.label(RichText::new(text).color(color).size(11.5)));
}

/// A coloured dot followed by text, both in `color`. Painted as one item so
/// it reads the same inside left-to-right and right-to-left layouts.
pub fn status_dot(ui: &mut Ui, text: &str, color: Color32) {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(13.0), color);
    let size = vec2(14.0 + galley.size().x, galley.size().y.max(16.0));
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().circle_filled(pos2(rect.left() + 4.0, rect.center().y), 4.0, color);
    let text_pos = pos2(rect.left() + 14.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, color);
}

/// Filled accent button for the main action of a section.
pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let p = palette(ui);
    let button = Button::new(RichText::new(text).font(title_font(ui.ctx(), 14.0)).color(p.on_accent))
        .fill(p.accent)
        .stroke(Stroke::NONE)
        .corner_radius(8)
        .min_size(vec2(72.0, CONTROL_HEIGHT));
    ui.add_enabled(enabled, button).on_hover_cursor(CursorIcon::PointingHand)
}

/// Plain button with the same height as `primary_button`.
pub fn secondary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let button = Button::new(RichText::new(text).size(14.0)).corner_radius(8).min_size(vec2(0.0, CONTROL_HEIGHT));
    ui.add_enabled(enabled, button).on_hover_cursor(CursorIcon::PointingHand)
}

/// Segmented control; returns true when the selection changed.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, String)]) -> bool {
    let p = palette(ui);
    let selected_fill = if ui.visuals().dark_mode { p.hover } else { p.card };
    let mut changed = false;
    Frame::new().fill(p.subtle).corner_radius(8).inner_margin(Margin::same(2)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        // Inside a right-to-left row the items are placed from the right, so
        // feed them in reverse to keep the visual order.
        let reverse = ui.layout().prefer_right_to_left();
        ui.horizontal(|ui| {
            let ordered: Vec<_> = if reverse { options.iter().rev().collect() } else { options.iter().collect() };
            for (option, label) in ordered {
                let selected = *value == *option;
                let (fill, color) = if selected { (selected_fill, p.text) } else { (Color32::TRANSPARENT, p.muted) };
                let stroke = if selected && !ui.visuals().dark_mode { Stroke::new(1.0, p.card_stroke) } else { Stroke::NONE };
                let button = Button::new(RichText::new(label).size(13.0).color(color))
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(6)
                    .min_size(vec2(64.0, 26.0));
                if ui.add(button).on_hover_cursor(CursorIcon::PointingHand).clicked() && !selected {
                    *value = *option;
                    changed = true;
                }
            }
        });
    });
    changed
}

/// Full-width row for a recent host: initial on a brand-coloured disc, the
/// name with its system when known, a button for its terminal sessions unless
/// it has none, and on hover a connect hint and a remove button.
pub fn host_row(ui: &mut Ui, host: &str, system: Option<&str>, enabled: bool, has_terminal: bool) -> RowClick {
    let p = palette(ui);
    let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
    let remove_rect = Rect::from_center_size(pos2(rect.right() - 10.0, rect.center().y), vec2(24.0, 24.0));
    let remove = ui.interact(remove_rect, row.id.with("remove"), Sense::click());
    let terminal_rect = Rect::from_center_size(pos2(remove_rect.left() - 32.0, rect.center().y), vec2(48.0, 26.0));
    let terminal = has_terminal.then(|| ui.interact(terminal_rect, row.id.with("terminal"), Sense::click()));
    let hovered = row.hovered() || remove.hovered() || terminal.as_ref().is_some_and(|t| t.hovered());
    let painter = ui.painter();
    if hovered {
        painter.rect_filled(rect.expand2(vec2(CARD_PADDING_X as f32 - 6.0, -4.0)), 8, p.subtle);
    }
    let center = pos2(rect.left() + 14.0, rect.center().y);
    painter.circle_filled(center, 14.0, brand::NAVY_TOP);
    painter.circle_stroke(center, 14.0, Stroke::new(1.0, brand::CYAN.gamma_multiply(0.5)));
    painter.text(center, Align2::CENTER_CENTER, host_initial(host), title_font(ui.ctx(), 13.0), Color32::WHITE);
    let name_color = if enabled { p.text } else { p.muted };
    let name = painter.text(pos2(rect.left() + 38.0, rect.center().y), Align2::LEFT_CENTER, host, FontId::proportional(14.0), name_color);
    if let Some(system) = system {
        painter.text(pos2(name.right() + 8.0, rect.center().y), Align2::LEFT_CENTER, system, FontId::proportional(12.0), p.muted);
    }
    if let Some(terminal) = &terminal {
        painter.rect_filled(terminal_rect, 7, if terminal.hovered() { p.hover } else { p.subtle });
        painter.rect_stroke(terminal_rect, 7, Stroke::new(1.0, p.card_stroke), StrokeKind::Inside);
        painter.text(terminal_rect.center(), Align2::CENTER_CENTER, "终端", FontId::proportional(13.0), p.text);
    }
    if hovered {
        let remove_color = if remove.hovered() { p.red } else { p.muted };
        painter.text(remove_rect.center(), Align2::CENTER_CENTER, "×", FontId::proportional(18.0), remove_color);
        if enabled {
            let hint = pos2(if has_terminal { terminal_rect.left() - 8.0 } else { remove_rect.left() - 6.0 }, rect.center().y);
            painter.text(hint, Align2::RIGHT_CENTER, "连接", FontId::proportional(13.0), p.accent);
        }
    }
    if remove.on_hover_text("从列表中移除").clicked() {
        RowClick::Remove
    } else if terminal.is_some_and(|t| t.on_hover_text("打开终端会话").on_hover_cursor(CursorIcon::PointingHand).clicked()) {
        RowClick::Terminal
    } else if enabled && row.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        RowClick::Open
    } else {
        RowClick::None
    }
}

/// Upper-case first letter of the host name (after any `user@`).
fn host_initial(host: &str) -> String {
    let name = host.rsplit('@').next().unwrap_or(host);
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

/// Message in a tinted box, red for errors, with optional collapsed details.
pub fn message_box(ui: &mut Ui, text: &str, detail: Option<&str>, error: bool) {
    let p = palette(ui);
    let color = if error { p.red } else { p.muted };
    Frame::new()
        .fill(if error { p.red.gamma_multiply(0.08) } else { p.subtle })
        .corner_radius(8)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(RichText::new(text).color(color).size(13.0));
            if let Some(detail) = detail {
                egui::CollapsingHeader::new(RichText::new("详细信息").size(12.0).color(p.muted))
                    .id_salt(text)
                    .show(ui, |ui| ui.label(RichText::new(detail).size(12.0).color(p.muted)));
            }
        });
}

/// "name ……… fix-link ● state" row; returns true when the fix link was clicked.
pub fn status_row(ui: &mut Ui, name: &str, ok: bool, words: (&str, &str), fix: Option<&str>) -> bool {
    let p = palette(ui);
    let mut clicked = false;
    row(
        ui,
        |ui| row_title(ui, name, None),
        |ui| {
            let (text, color) = if ok { (words.0, p.green) } else { (words.1, p.orange) };
            status_dot(ui, text, color);
            if let (false, Some(fix)) = (ok, fix) {
                ui.add_space(6.0);
                clicked = ui.link(RichText::new(fix).size(13.0)).on_hover_cursor(CursorIcon::PointingHand).clicked();
            }
        },
    );
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_skips_user_part() {
        assert_eq!(host_initial("me@studio.local"), "S");
        assert_eq!(host_initial("mac-mini"), "M");
        assert_eq!(host_initial(""), "");
    }
}
