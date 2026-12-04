//! Output resolution shared by every capture source.

/// Largest frame H.264 allows (level 5.2), in 16x16 macroblocks. The hardware
/// encoder fails on bigger frames and the client's decoder rejects them.
pub const MAX_MACROBLOCKS: u32 = 36_864;

/// Output size in pixels: native pixel size (`points * scale`) capped at
/// `max_width` and at `MAX_MACROBLOCKS`, aspect ratio kept, height rounded to
/// nearest, both dimensions even (encoders need 4:2:0 chroma) and at least 2.
/// A non-finite or non-positive `scale` counts as 1.
pub fn output_size(width_pt: u32, height_pt: u32, scale: f32, max_width: u32) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { f64::from(scale) } else { 1.0 };
    let native_w = (f64::from(width_pt) * scale).round().max(2.0);
    let native_h = (f64::from(height_pt) * scale).round().max(2.0);
    let size_at = |w: f64| {
        let even = |v: f64| ((v as u32) & !1).max(2);
        (even(w), even((native_h * w / native_w).round()))
    };
    let mut w = native_w.min(f64::from(max_width.max(2)));
    let (ew, eh) = size_at(w);
    let blocks = macroblocks(ew, eh);
    if blocks > MAX_MACROBLOCKS {
        // Scale both sides by the area ratio, then step down past rounding.
        w = (w * (f64::from(MAX_MACROBLOCKS) / f64::from(blocks)).sqrt()).floor();
        while w > 2.0 && macroblocks(size_at(w).0, size_at(w).1) > MAX_MACROBLOCKS {
            w -= 2.0;
        }
    }
    size_at(w)
}

fn macroblocks(width: u32, height: u32) -> u32 {
    width.div_ceil(16) * height.div_ceil(16)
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
    fn stays_within_h264_frame_limit() {
        // 16:10 5K (2560x1600 pt @2x) capped at 4096 wide would be 4096x2560.
        let (w, h) = output_size(2560, 1600, 2.0, 4096);
        assert!(macroblocks(w, h) <= MAX_MACROBLOCKS, "{w}x{h}");
        assert!(w > 3800 && (f64::from(w) / f64::from(h) - 1.6).abs() < 0.01, "{w}x{h}");
        // Sizes already within the limit are untouched.
        assert_eq!(output_size(2560, 1440, 2.0, 4096), (4096, 2304));
        assert_eq!(output_size(1728, 1117, 2.0, 4096), (3456, 2234));
        assert_eq!(output_size(1920, 1080, 2.0, 4096), (3840, 2160));
    }

    #[test]
    fn degenerate_inputs_stay_at_least_two() {
        assert_eq!(output_size(1440, 900, f32::NAN, 0), (2, 2));
        assert_eq!(output_size(0, 0, 1.0, 1920), (2, 2));
        assert_eq!(output_size(1280, 720, -1.0, 1920), (1280, 720));
    }
}
