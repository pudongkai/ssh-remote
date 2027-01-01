//! Input injection with `SendInput`. The arithmetic (desktop pixels to the
//! 0..65535 absolute range, wheel deltas, scancodes) is plain Rust and builds
//! on every OS so it is tested anywhere; `WinInjector` itself is Windows only.

use sshr_proto::{keymap, ScrollUnit};

use super::displays::Monitor;
use crate::input_common::{DisplayRect, ScrollAccumulator};

#[cfg(windows)]
mod sendinput;
#[cfg(windows)]
pub use sendinput::{mouse_input, send, WinInjector};

/// The virtual desktop (bounding box of all monitors) in physical pixels,
/// as `GetSystemMetrics(SM_*VIRTUALSCREEN)` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VirtualRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Maps a desktop pixel to the absolute range `MOUSEEVENTF_VIRTUALDESK`
/// expects. Windows turns an absolute value `a` back into the pixel
/// `a * size / 65536`; rounding up here makes that land exactly on the
/// requested pixel whether Windows truncates or rounds. Pixels outside the
/// virtual desktop are clamped to its edge.
pub fn to_absolute(px: f64, py: f64, desktop: VirtualRect) -> (i32, i32) {
    let axis = |p: f64, origin: i32, size: i32| -> i32 {
        let size = i64::from(size.max(1));
        let p = if p.is_finite() { p.floor() as i64 } else { 0 };
        let offset = (p - i64::from(origin)).clamp(0, size - 1);
        ((offset * 65536 + size - 1) / size).min(65535) as i32
    };
    (axis(px, desktop.x, desktop.width), axis(py, desktop.y, desktop.height))
}

/// A monitor's desktop rectangle as the target for `normalized_to_global`.
pub fn monitor_rect(monitor: &Monitor) -> DisplayRect {
    DisplayRect {
        x: f64::from(monitor.left),
        y: f64::from(monitor.top),
        width: f64::from(monitor.width),
        height: f64::from(monitor.height),
    }
}

/// One wheel notch (`WHEEL_DELTA`).
pub const WHEEL_DELTA: f32 = 120.0;
/// Trackpad travel, in points, that counts as one wheel notch.
pub const PIXELS_PER_NOTCH: f32 = 40.0;

/// Converts protocol scroll deltas into wheel amounts for `mouseData`.
/// Partial notches are passed on (high-resolution aware programs scroll
/// smoothly) and only sub-unit remainders are carried.
///
/// The protocol follows winit: positive `dy` moves content down (reveals
/// what is above) and positive `dx` moves content right. On Windows a
/// positive `WHEEL` scrolls up, the same as `dy`, while a positive `HWHEEL`
/// scrolls right, the opposite of `dx`.
#[derive(Debug, Default)]
pub struct WheelConverter {
    rest: ScrollAccumulator,
}

impl WheelConverter {
    /// Returns `(hwheel, wheel)`; zero means nothing to send on that axis.
    pub fn add(&mut self, dx: f32, dy: f32, unit: ScrollUnit) -> (i32, i32) {
        let per_unit = match unit {
            ScrollUnit::Line => WHEEL_DELTA,
            ScrollUnit::Pixel => WHEEL_DELTA / PIXELS_PER_NOTCH,
        };
        self.rest.add(-dx * per_unit, dy * per_unit)
    }
}

/// `KEYBDINPUT.wScan` and whether the key needs `KEYEVENTF_EXTENDEDKEY`,
/// `None` for mac keys without a PC counterpart (such as Fn).
pub fn scancode(keycode: u16) -> Option<(u16, bool)> {
    let scan = keymap::mac_to_win_scancode(keycode)?;
    Some((scan & 0xFF, keymap::is_extended(scan)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_common::normalized_to_global;
    use crate::windows::convert::Rotation;

    /// Pixel Windows lands on for an absolute value, truncating or rounding.
    fn back(a: i32, origin: i32, size: i32) -> (i32, i32) {
        let exact = f64::from(a) * f64::from(size) / 65536.0;
        (origin + exact.floor() as i32, origin + exact.round() as i32)
    }

    #[test]
    fn edges_map_to_the_absolute_range() {
        let desktop = VirtualRect { x: 0, y: 0, width: 1920, height: 1080 };
        assert_eq!(to_absolute(0.0, 0.0, desktop), (0, 0));
        let (ax, ay) = to_absolute(1919.0, 1079.0, desktop);
        assert!(ax <= 65535 && ay <= 65535);
        assert_eq!(back(ax, 0, 1920), (1919, 1919));
        assert_eq!(back(ay, 0, 1080), (1079, 1079));
        // Outside the desktop clamps to the edges.
        assert_eq!(to_absolute(-50.0, f64::NAN, desktop), (0, 0));
        assert_eq!(to_absolute(5000.0, 5000.0, desktop), (ax, ay));
    }

    #[test]
    fn every_pixel_round_trips() {
        for (origin, size) in [(0, 1920), (-1280, 3200), (-2160, 4320), (0, 1), (100, 7)] {
            let desktop = VirtualRect { x: origin, y: 0, width: size, height: 1 };
            for p in origin..origin + size {
                let (a, _) = to_absolute(f64::from(p), 0.0, desktop);
                assert!((0..=65535).contains(&a));
                assert_eq!(back(a, origin, size), (p, p), "pixel {p} of {size} at {origin}");
            }
        }
    }

    #[test]
    fn monitor_left_of_primary_has_negative_pixels() {
        // Primary 1920x1080 at the origin, a 1280x1024 monitor to its left.
        let desktop = VirtualRect { x: -1280, y: 0, width: 3200, height: 1080 };
        let left = Monitor {
            device: "left".into(),
            adapter: "gpu".into(),
            left: -1280,
            top: 56,
            width: 1280,
            height: 1024,
            rotation: Rotation::Identity,
            scale: 1.25,
        };
        let (px, py) = normalized_to_global(monitor_rect(&left), 0.0, 0.0);
        assert_eq!((px, py), (-1280.0, 56.0));
        let (ax, ay) = to_absolute(px, py, desktop);
        assert_eq!(ax, 0);
        assert_eq!(back(ay, 0, 1080).0, 56);
        let (px, _) = normalized_to_global(monitor_rect(&left), 1.0, 0.5);
        assert_eq!(back(to_absolute(px, 0.0, desktop).0, -1280, 3200).0, -1);
        // The primary's origin sits 1280 pixels into the virtual desktop.
        assert_eq!(back(to_absolute(0.0, 0.0, desktop).0, -1280, 3200).0, 0);
    }

    #[test]
    fn lines_are_whole_notches() {
        let mut w = WheelConverter::default();
        assert_eq!(w.add(0.0, 1.0, ScrollUnit::Line), (0, 120));
        assert_eq!(w.add(0.0, -2.0, ScrollUnit::Line), (0, -240));
        // Content moving right is a wheel tilted left.
        assert_eq!(w.add(1.0, 0.0, ScrollUnit::Line), (-120, 0));
        assert_eq!(w.add(0.25, 0.0, ScrollUnit::Line), (-30, 0));
    }

    #[test]
    fn pixels_become_fractions_of_a_notch() {
        let mut w = WheelConverter::default();
        assert_eq!(w.add(0.0, PIXELS_PER_NOTCH, ScrollUnit::Pixel), (0, 120));
        assert_eq!(w.add(0.0, 10.0, ScrollUnit::Pixel), (0, 30));
        // Slow movement below one wheel unit is carried, not lost.
        assert_eq!(w.add(0.0, 0.2, ScrollUnit::Pixel), (0, 0));
        assert_eq!(w.add(0.0, 0.2, ScrollUnit::Pixel), (0, 1));
        assert_eq!(w.add(-4.0, f32::NAN, ScrollUnit::Pixel), (12, 0));
    }

    #[test]
    fn scancodes_split_the_extended_prefix() {
        assert_eq!(scancode(0x00), Some((0x1E, false))); // A
        assert_eq!(scancode(0x37), Some((0x5B, true))); // Command → left Win
        assert_eq!(scancode(0x36), Some((0x5C, true))); // right Command → right Win
        assert_eq!(scancode(0x3B), Some((0x1D, false))); // Control
        assert_eq!(scancode(0x3E), Some((0x1D, true))); // right Control
        assert_eq!(scancode(0x3A), Some((0x38, false))); // Option → left Alt
        assert_eq!(scancode(0x3D), Some((0x38, true))); // right Option → right Alt
        assert_eq!(scancode(0x3F), None); // Fn
    }
}
