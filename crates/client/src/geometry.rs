//! Letterbox layout and pointer coordinate mapping (pure functions).

/// Area of the window, in physical pixels, that shows the remote picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Largest rectangle with the content's aspect ratio centred in the window;
/// the rest is black bars.
pub fn letterbox(window: (u32, u32), content: (u32, u32)) -> Viewport {
    let (ww, wh) = (window.0 as f32, window.1 as f32);
    if content.0 == 0 || content.1 == 0 || ww == 0.0 || wh == 0.0 {
        return Viewport { x: 0.0, y: 0.0, width: ww, height: wh };
    }
    let scale = (ww / content.0 as f32).min(wh / content.1 as f32);
    let width = content.0 as f32 * scale;
    let height = content.1 as f32 * scale;
    Viewport { x: (ww - width) / 2.0, y: (wh - height) / 2.0, width, height }
}

/// Maps a window position to 0..1 coordinates on the remote display.
/// Positions over the black bars are clamped to the nearest edge so the
/// pointer can still reach the remote screen border when overshooting.
pub fn to_remote(pos: (f64, f64), view: Viewport) -> Option<(f32, f32)> {
    if view.width <= 0.0 || view.height <= 0.0 {
        return None;
    }
    let x = ((pos.0 as f32 - view.x) / view.width).clamp(0.0, 1.0);
    let y = ((pos.1 as f32 - view.y) / view.height).clamp(0.0, 1.0);
    Some((x, y))
}

/// Window size (logical points) showing `content` at its aspect ratio,
/// as large as possible within `limit` without upscaling past the content size.
pub fn fit_size(content: (u32, u32), limit: (f64, f64)) -> (f64, f64) {
    let (cw, ch) = (content.0.max(1) as f64, content.1.max(1) as f64);
    let scale = (limit.0 / cw).min(limit.1 / ch).min(1.0);
    ((cw * scale).round().max(1.0), (ch * scale).round().max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_pillarbox_and_exact() {
        // Wider window: bars left and right.
        assert_eq!(letterbox((2000, 720), (1280, 720)), Viewport { x: 360.0, y: 0.0, width: 1280.0, height: 720.0 });
        // Taller window: bars top and bottom.
        assert_eq!(letterbox((640, 720), (1280, 720)), Viewport { x: 0.0, y: 180.0, width: 640.0, height: 360.0 });
        assert_eq!(letterbox((1280, 720), (1280, 720)), Viewport { x: 0.0, y: 0.0, width: 1280.0, height: 720.0 });
        // No frame yet: whole window.
        assert_eq!(letterbox((800, 600), (0, 0)), Viewport { x: 0.0, y: 0.0, width: 800.0, height: 600.0 });
    }

    #[test]
    fn remote_coordinates() {
        let view = letterbox((2000, 720), (1280, 720));
        assert_eq!(to_remote((360.0, 0.0), view), Some((0.0, 0.0)));
        assert_eq!(to_remote((1000.0, 360.0), view), Some((0.5, 0.5)));
        assert_eq!(to_remote((1640.0, 720.0), view), Some((1.0, 1.0)));
        // Over the bars: clamped to the edge.
        assert_eq!(to_remote((10.0, 360.0), view), Some((0.0, 0.5)));
        assert_eq!(to_remote((1990.0, -5.0), view), Some((1.0, 0.0)));
        let empty = Viewport { x: 0.0, y: 0.0, width: 0.0, height: 0.0 };
        assert_eq!(to_remote((1.0, 1.0), empty), None);
    }

    #[test]
    fn fit_keeps_aspect() {
        assert_eq!(fit_size((1280, 720), (2000.0, 2000.0)), (1280.0, 720.0));
        assert_eq!(fit_size((3840, 2160), (1920.0, 1200.0)), (1920.0, 1080.0));
        assert_eq!(fit_size((1440, 900), (1000.0, 500.0)), (800.0, 500.0));
    }
}
