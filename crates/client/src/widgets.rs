//! Styled building blocks for the home window, drawn with `theme` colours.

use egui::{
    pos2, vec2, Align, Align2, Button, Color32, CursorIcon, FontId, Frame, Layout, Margin, Rect, Response, RichText,
    Sense, Stroke, Ui,
};

use crate::theme::{palette, title_font};

/// What happened to a host row this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowClick {
    None,
    Open,
    Remove,
}

/// A rounded card with a bold title and an optional badge on the right.
pub fn card(ui: &mut Ui, title: &str, badge_text: Option<(&str, Color32)>, content: impl FnOnce(&mut Ui)) {
    let p = palette(ui);
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.card_stroke))
        .corner_radius(12)
        .inner_margin(Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).font(title_font(ui.ctx(), 16.0)));
                if let Some((text, color)) = badge_text {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| badge(ui, text, color));
                }
            });
            ui.add_space(2.0);
            content(ui);
        });
    ui.add_space(10.0);
}

/// Small rounded label on a tint of its own colour.
pub fn badge(ui: &mut Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(color.gamma_multiply(0.14))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| ui.label(RichText::new(text).color(color).size(12.0)));
}

/// Filled accent button for the main action of a card.
pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let p = palette(ui);
    let button = Button::new(RichText::new(text).color(Color32::WHITE)).fill(p.accent).min_size(vec2(76.0, 32.0));
    ui.add_enabled(enabled, button)
}

/// Plain button with the same height as `primary_button`.
pub fn secondary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    ui.add_enabled(enabled, Button::new(text).min_size(vec2(0.0, 32.0)))
}

/// Segmented control; returns true when the selection changed.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, String)]) -> bool {
    let p = palette(ui);
    let selected_fill = if ui.visuals().dark_mode { p.hover } else { p.card };
    let mut changed = false;
    Frame::new().fill(p.subtle).corner_radius(8).inner_margin(Margin::same(3)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.horizontal(|ui| {
            for (option, label) in options {
                let selected = *value == *option;
                let (fill, color) = if selected { (selected_fill, p.text) } else { (Color32::TRANSPARENT, p.muted) };
                let button = Button::new(RichText::new(label).color(color))
                    .fill(fill)
                    .stroke(Stroke::NONE)
                    .corner_radius(6)
                    .min_size(vec2(68.0, 26.0));
                if ui.add(button).on_hover_cursor(CursorIcon::PointingHand).clicked() && !selected {
                    *value = *option;
                    changed = true;
                }
            }
        });
    });
    changed
}

/// Full-width row for a recent host: initial in a circle, the name, and on
/// hover a connect hint and a remove button.
pub fn host_row(ui: &mut Ui, host: &str, enabled: bool) -> RowClick {
    let p = palette(ui);
    let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    let remove_rect = Rect::from_center_size(pos2(rect.right() - 20.0, rect.center().y), vec2(26.0, 26.0));
    let remove = ui.interact(remove_rect, row.id.with("remove"), Sense::click());
    let hovered = row.hovered() || remove.hovered();
    let painter = ui.painter();
    if hovered {
        painter.rect_filled(rect, 8, p.subtle);
    }
    let center = pos2(rect.left() + 24.0, rect.center().y);
    painter.circle_filled(center, 12.0, p.accent.gamma_multiply(0.14));
    painter.text(center, Align2::CENTER_CENTER, host_initial(host), FontId::proportional(12.0), p.accent);
    let name_color = if enabled { p.text } else { p.muted };
    painter.text(pos2(rect.left() + 48.0, rect.center().y), Align2::LEFT_CENTER, host, FontId::proportional(14.0), name_color);
    if hovered {
        let remove_color = if remove.hovered() { p.red } else { p.muted };
        painter.text(remove_rect.center(), Align2::CENTER_CENTER, "×", FontId::proportional(17.0), remove_color);
        if enabled {
            let hint = pos2(remove_rect.left() - 6.0, rect.center().y);
            painter.text(hint, Align2::RIGHT_CENTER, "连接", FontId::proportional(13.0), p.accent);
        }
    }
    if remove.on_hover_text("从列表中移除").clicked() {
        RowClick::Remove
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
            ui.label(RichText::new(text).color(color).size(13.0));
            if let Some(detail) = detail {
                egui::CollapsingHeader::new(RichText::new("详细信息").size(12.0).color(p.muted))
                    .id_salt(text)
                    .show(ui, |ui| ui.label(RichText::new(detail).size(12.0).color(p.muted)));
            }
        });
}

/// "name ……… ● state" with an optional link to fix it on the right.
pub fn status_row(ui: &mut Ui, name: &str, ok: bool, words: (&str, &str), fix: Option<&str>) -> bool {
    let p = palette(ui);
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.set_min_height(24.0);
        ui.label(name);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let (false, Some(fix)) = (ok, fix) {
                clicked = ui.link(RichText::new(fix).size(13.0)).clicked();
            }
            let (text, color) = if ok { (words.0, p.green) } else { (words.1, p.orange) };
            ui.label(RichText::new(format!("● {text}")).color(color));
        });
    });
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
