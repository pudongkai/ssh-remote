//! Look of the home window: navy and cyan light and dark palettes taken from
//! the app icon, following the system appearance, plus spacing and type sizes.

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
    /// Text on an `accent` fill.
    pub on_accent: Color32,
    pub green: Color32,
    pub orange: Color32,
    pub red: Color32,
}

const LIGHT: Palette = Palette {
    window: Color32::from_rgb(0xf3, 0xf5, 0xf8),
    card: Color32::WHITE,
    card_stroke: Color32::from_rgb(0xe1, 0xe6, 0xed),
    subtle: Color32::from_rgb(0xed, 0xf1, 0xf5),
    hover: Color32::from_rgb(0xe1, 0xe7, 0xee),
    text: Color32::from_rgb(0x14, 0x20, 0x33),
    muted: Color32::from_rgb(0x64, 0x72, 0x88),
    accent: Color32::from_rgb(0x02, 0x84, 0xc7),
    on_accent: Color32::WHITE,
    green: Color32::from_rgb(0x1f, 0x8a, 0x4c),
    orange: Color32::from_rgb(0xc2, 0x4e, 0x00),
    red: Color32::from_rgb(0xd0, 0x2b, 0x2b),
};

const DARK: Palette = Palette {
    window: Color32::from_rgb(0x0f, 0x17, 0x24),
    card: Color32::from_rgb(0x17, 0x22, 0x33),
    card_stroke: Color32::from_rgb(0x24, 0x31, 0x47),
    subtle: Color32::from_rgb(0x1f, 0x2b, 0x3e),
    hover: Color32::from_rgb(0x2a, 0x38, 0x50),
    text: Color32::from_rgb(0xe8, 0xee, 0xf6),
    muted: Color32::from_rgb(0x8b, 0x9a, 0xb0),
    accent: Color32::from_rgb(0x3f, 0xd3, 0xe8),
    on_accent: Color32::from_rgb(0x0b, 0x1e, 0x33),
    green: Color32::from_rgb(0x34, 0xd3, 0x7a),
    orange: Color32::from_rgb(0xff, 0xa8, 0x3d),
    red: Color32::from_rgb(0xff, 0x5c, 0x5c),
};

/// Colours of the app icon, used by the header banner and logo in both appearances.
pub mod brand {
    use egui::Color32;

    pub const NAVY_TOP: Color32 = Color32::from_rgb(0x24, 0x43, 0x5e);
    pub const NAVY_BOTTOM: Color32 = Color32::from_rgb(0x15, 0x26, 0x42);
    pub const CYAN: Color32 = Color32::from_rgb(0x3f, 0xe6, 0xf5);
}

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
            // Stop scrolling at the content edge instead of rubber-banding past it.
            style.spacing.scroll.kinetic.rubber_band = false;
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
