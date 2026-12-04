//! Header banner of the home window: the app logo on a navy gradient with
//! the title, a tagline and the connection state. Colours come from the app
//! icon so the banner looks the same in light and dark appearance.

use egui::epaint::{tessellator::path::rounded_rectangle, CubicBezierShape, Mesh, RoundedRect};
use egui::{pos2, vec2, Align2, Color32, FontId, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui};

use crate::theme::{brand, title_font};

const HEIGHT: f32 = 104.0;
const LOGO_SIZE: f32 = 60.0;

/// Draws the banner across the available width. `status` is a short state
/// line shown as a pill on the right, with the colour of its dot.
pub fn banner(ui: &mut Ui, status: (&str, Color32)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
    let painter = ui.painter_at(rect.expand(2.0));
    gradient_rounded_rect(&painter, rect, 14.0, brand::NAVY_TOP, brand::NAVY_BOTTOM);
    trail(&painter, rect);

    let logo_rect = Rect::from_center_size(pos2(rect.left() + 20.0 + LOGO_SIZE / 2.0, rect.center().y), vec2(LOGO_SIZE, LOGO_SIZE));
    logo(&painter, logo_rect);

    let text_left = logo_rect.right() + 16.0;
    let title_font = title_font(ui.ctx(), 22.0);
    painter.text(pos2(text_left, rect.center().y - 4.0), Align2::LEFT_BOTTOM, "SSH Remote", title_font, Color32::WHITE);
    let tagline = "通过 SSH 查看和控制另一台 Mac";
    let tagline_color = Color32::from_white_alpha(170);
    painter.text(pos2(text_left, rect.center().y + 4.0), Align2::LEFT_TOP, tagline, FontId::proportional(13.0), tagline_color);

    status_pill(&painter, pos2(rect.right() - 16.0, rect.top() + 16.0), status.0, status.1);
    ui.add_space(12.0);
}

/// The app icon: two glowing nodes joined by a dashed curve on a navy tile.
pub fn logo(painter: &Painter, rect: Rect) {
    let size = rect.width();
    let radius = size * 0.225;
    gradient_rounded_rect(painter, rect, radius, Color32::from_rgb(0x2e, 0x55, 0x75), Color32::from_rgb(0x1a, 0x30, 0x4e));
    painter.rect_stroke(rect, radius, Stroke::new(1.0, Color32::from_white_alpha(40)), egui::StrokeKind::Inside);

    let at = |x: f32, y: f32| rect.min + vec2(x, y) * size;
    let (left, right) = (at(0.243, 0.716), at(0.757, 0.323));
    let pull = vec2(0.303 * size, 0.0);
    let curve = CubicBezierShape::from_points_stroke([left, left + pull, right - pull, right], false, Color32::TRANSPARENT, Stroke::NONE);
    let dash = Stroke::new((size * 0.022).max(1.2), brand::CYAN);
    painter.extend(Shape::dashed_line(&curve.flatten(Some(0.1)), dash, size * 0.04, size * 0.034));
    for center in [left, right] {
        node(painter, center, size * 0.097);
    }
}

/// A white disc with a soft cyan halo.
fn node(painter: &Painter, center: Pos2, radius: f32) {
    for (grow, alpha) in [(2.2, 0.10), (1.6, 0.22), (1.25, 0.45)] {
        painter.circle_filled(center, radius * grow, brand::CYAN.gamma_multiply(alpha));
    }
    painter.circle_filled(center, radius, Color32::WHITE);
}

/// A faint copy of the logo's link across the right of the banner, as texture.
fn trail(painter: &Painter, rect: Rect) {
    let start = pos2(rect.right() - 250.0, rect.bottom() + 6.0);
    let end = pos2(rect.right() + 10.0, rect.top() + 34.0);
    let pull = vec2(120.0, 0.0);
    let curve = CubicBezierShape::from_points_stroke([start, start + pull, end - pull, end], false, Color32::TRANSPARENT, Stroke::NONE);
    let stroke = Stroke::new(2.0, brand::CYAN.gamma_multiply(0.18));
    painter.extend(Shape::dashed_line(&curve.flatten(Some(0.2)), stroke, 7.0, 7.0));
}

/// Rounded pill anchored at its top-right corner: coloured dot and text.
fn status_pill(painter: &Painter, top_right: Pos2, text: &str, dot: Color32) {
    let font = FontId::proportional(12.0);
    let galley = painter.layout_no_wrap(text.to_string(), font, Color32::WHITE);
    let size = vec2(galley.size().x + 32.0, 24.0);
    let rect = Rect::from_min_size(pos2(top_right.x - size.x, top_right.y), size);
    painter.rect_filled(rect, 12.0, Color32::from_white_alpha(22));
    let dot_center = pos2(rect.left() + 13.0, rect.center().y);
    painter.circle_filled(dot_center, 6.0, dot.gamma_multiply(0.3));
    painter.circle_filled(dot_center, 3.5, dot);
    painter.galley(pos2(rect.left() + 23.0, rect.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
}

/// Fills a rounded rectangle with a top-to-bottom gradient. The outline is
/// convex, so a fan from its centre covers it. The mesh edge is not
/// anti-aliased, so a plain fill in the middle colour goes underneath to
/// supply the feathered edge.
fn gradient_rounded_rect(painter: &Painter, rect: Rect, radius: f32, top: Color32, bottom: Color32) {
    painter.rect_filled(rect, radius, top.lerp_to_gamma(bottom, 0.5));
    let mut outline = Vec::new();
    rounded_rectangle(&mut outline, RoundedRect::new(rect, radius));
    let color_at = |y: f32| top.lerp_to_gamma(bottom, ((y - rect.top()) / rect.height()).clamp(0.0, 1.0));
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.center(), color_at(rect.center().y));
    for &p in &outline {
        mesh.colored_vertex(p, color_at(p.y));
    }
    let n = outline.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    painter.add(mesh);
}
