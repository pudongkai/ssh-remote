//! Look of the home window: macOS-like light and dark palettes that follow
//! the system appearance, spacing and type sizes.

use egui::{Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle, Theme, ThemePreference, Vec2};

/// Font family for titles; registered by `egui_window` when a bold face exists.
pub const BOLD: &str = "bold";

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub window: Color32,
    pub card: Color32,
    pub card_stroke: Color32,
    /// Hover and pressed background inside cards, and segmented control track.
    pub subtle: Color32,
    pub hover: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub green: Color32,
    pub orange: Color32,
    pub red: Color32,
}

const LIGHT: Palette = Palette {
    window: Color32::from_rgb(0xf2, 0xf2, 0xf7),
    card: Color32::WHITE,
    card_stroke: Color32::from_rgb(0xe3, 0xe3, 0xe8),
    subtle: Color32::from_rgb(0xec, 0xec, 0xf0),
    hover: Color32::from_rgb(0xe2, 0xe2, 0xe7),
    text: Color32::from_rgb(0x1d, 0x1d, 0x1f),
    muted: Color32::from_rgb(0x6e, 0x6e, 0x73),
    accent: Color32::from_rgb(0x00, 0x7a, 0xff),
    green: Color32::from_rgb(0x24, 0x8a, 0x3d),
    orange: Color32::from_rgb(0xc9, 0x34, 0x00),
    red: Color32::from_rgb(0xd7, 0x00, 0x15),
};

const DARK: Palette = Palette {
    window: Color32::from_rgb(0x1c, 0x1c, 0x1e),
    card: Color32::from_rgb(0x2c, 0x2c, 0x2e),
    card_stroke: Color32::from_rgb(0x3a, 0x3a, 0x3c),
    subtle: Color32::from_rgb(0x3a, 0x3a, 0x3c),
    hover: Color32::from_rgb(0x48, 0x48, 0x4a),
    text: Color32::from_rgb(0xf5, 0xf5, 0xf7),
    muted: Color32::from_rgb(0x98, 0x98, 0x9d),
    accent: Color32::from_rgb(0x0a, 0x84, 0xff),
    green: Color32::from_rgb(0x30, 0xd1, 0x58),
    orange: Color32::from_rgb(0xff, 0x9f, 0x0a),
    red: Color32::from_rgb(0xff, 0x45, 0x3a),
};

pub fn palette(ui: &egui::Ui) -> Palette {
    if ui.visuals().dark_mode {
        DARK
    } else {
        LIGHT
    }
}

/// Font for titles: the bold face when available, else the regular one.
pub fn title_font(ctx: &egui::Context, size: f32) -> FontId {
    let bold = FontFamily::Name(BOLD.into());
    let has_bold = ctx.fonts(|f| f.families().contains(&bold));
    FontId::new(size, if has_bold { bold } else { FontFamily::Proportional })
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(ThemePreference::System);
    for (theme, palette) in [(Theme::Light, LIGHT), (Theme::Dark, DARK)] {
        ctx.style_mut_of(theme, |style| {
            style.spacing.item_spacing = Vec2::new(8.0, 6.0);
            style.spacing.button_padding = Vec2::new(12.0, 6.0);
            style.spacing.interact_size.y = 26.0;
            style.text_styles = [
                (TextStyle::Heading, FontId::proportional(17.0)),
                (TextStyle::Body, FontId::proportional(14.0)),
                (TextStyle::Button, FontId::proportional(14.0)),
                (TextStyle::Small, FontId::proportional(12.0)),
                (TextStyle::Monospace, FontId::monospace(13.0)),
            ]
            .into();
            style_visuals(&mut style.visuals, palette);
        });
    }
}

fn style_visuals(v: &mut egui::Visuals, p: Palette) {
    let radius = CornerRadius::same(7);
    v.panel_fill = p.window;
    v.window_fill = p.card;
    v.extreme_bg_color = p.card;
    v.text_edit_bg_color = Some(if v.dark_mode { p.subtle } else { p.window });
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = p.accent.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.weak_text_color = Some(p.muted);
    v.error_fg_color = p.red;
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active] {
        w.corner_radius = radius;
        w.expansion = 0.0;
    }
    // Text colour per widget state rather than an override, which would also recolour links.
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active] {
        w.fg_stroke.color = p.text;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.card_stroke);
    v.widgets.inactive.weak_bg_fill = p.subtle;
    v.widgets.inactive.bg_fill = p.subtle;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.hovered.weak_bg_fill = p.hover;
    v.widgets.hovered.bg_fill = p.hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.card_stroke);
    v.widgets.active.weak_bg_fill = p.card_stroke;
    v.widgets.active.bg_fill = p.card_stroke;
}
