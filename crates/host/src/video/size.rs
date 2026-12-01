//! Output resolution shared by every capture source.

/// Output size in pixels: native pixel size (`points * scale`) capped at
/// `max_width`, aspect ratio kept, height rounded to nearest, both dimensions
/// even (encoders need 4:2:0 chroma) and at least 2. A non-finite or
/// non-positive `scale` counts as 1.
pub fn output_size(width_pt: u32, height_pt: u32, scale: f32, max_width: u32) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { f64::from(scale) } else { 1.0 };
    let native_w = (f64::from(width_pt) * scale).round().max(2.0);
    let native_h = (f64::from(height_pt) * scale).round().max(2.0);
    let w = native_w.min(f64::from(max_width.max(2)));
    let h = (native_h * w / native_w).round();
    let even = |v: f64| ((v as u32) & !1).max(2);
    (even(w), even(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_caps_and_keeps_even() {
        // Retina 1440x900 pt -> 2880x1800 px, capped at 1920.
        assert_eq!(output_size(1440, 900, 2.0, 1920), (1920, 1200));
        // Smaller than the cap: native pixels.
        assert_eq!(output_size(1280, 720, 1.0, 1920), (1280, 720));
        // Odd width is made even; height is rounded to nearest, then made even.
        assert_eq!(output_size(1366, 768, 1.0, 1001), (1000, 562));
        assert_eq!(output_size(1280, 720, 1.0, 641), (640, 360));
        assert_eq!(output_size(1000, 333, 1.0, 1000), (1000, 332));
        assert_eq!(output_size(1000, 335, 1.0, 999), (998, 334));
    }

    #[test]
    fn degenerate_inputs_stay_at_least_two() {
        assert_eq!(output_size(1440, 900, f32::NAN, 0), (2, 2));
        assert_eq!(output_size(0, 0, 1.0, 1920), (2, 2));
        assert_eq!(output_size(1280, 720, -1.0, 1920), (1280, 720));
    }
}
