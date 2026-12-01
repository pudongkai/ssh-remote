//! Pure input bookkeeping for the CGEvent injector: coordinate mapping,
//! multi-click detection, held keys/buttons with modifier flags, and scroll
//! remainders. Nothing here touches the OS, so it is unit tested directly.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use core_graphics::event::{CGEventFlags, CGEventType, CGMouseButton};
use sshr_proto::MouseButtonKind;

/// A display rectangle in global points (CGDisplayBounds).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Maps 0..1 coordinates on the display to global points. Out-of-range input
/// is clamped so the cursor never leaves the selected display.
pub fn normalized_to_global(rect: DisplayRect, x: f32, y: f32) -> (f64, f64) {
    let clamp = |v: f32, len: f64| {
        let v = if v.is_finite() { f64::from(v).clamp(0.0, 1.0) } else { 0.0 };
        (v * len).min((len - 1.0).max(0.0))
    };
    (rect.x + clamp(x, rect.width), rect.y + clamp(y, rect.height))
}

/// Max time between presses that still counts as a multi-click.
pub const MULTI_CLICK_INTERVAL: Duration = Duration::from_millis(500);
/// Max cursor travel (points, per axis) between presses of a multi-click.
pub const MULTI_CLICK_DISTANCE: f64 = 4.0;

/// Computes CGEvent `clickState` (1 = single, 2 = double, 3 = triple, ...).
#[derive(Debug, Default)]
pub struct ClickTracker {
    last: Option<(MouseButtonKind, Instant, (f64, f64))>,
    count: i64,
}

impl ClickTracker {
    /// Registers a button press and returns its click count.
    pub fn press(&mut self, button: MouseButtonKind, at: Instant, pos: (f64, f64)) -> i64 {
        let continues = self.last.is_some_and(|(b, t, p)| {
            b == button
                && at.saturating_duration_since(t) <= MULTI_CLICK_INTERVAL
                && (pos.0 - p.0).abs() <= MULTI_CLICK_DISTANCE
                && (pos.1 - p.1).abs() <= MULTI_CLICK_DISTANCE
        });
        self.count = if continues { self.count + 1 } else { 1 };
        self.last = Some((button, at, pos));
        self.count
    }

    /// Click count to put on the matching release event.
    pub fn current(&self) -> i64 {
        self.count.max(1)
    }
}

fn button_index(button: MouseButtonKind) -> usize {
    match button {
        MouseButtonKind::Left => 0,
        MouseButtonKind::Right => 1,
        MouseButtonKind::Middle => 2,
    }
}

const BUTTONS: [MouseButtonKind; 3] = [MouseButtonKind::Left, MouseButtonKind::Right, MouseButtonKind::Middle];

pub fn cg_button(button: MouseButtonKind) -> CGMouseButton {
    match button {
        MouseButtonKind::Left => CGMouseButton::Left,
        MouseButtonKind::Right => CGMouseButton::Right,
        MouseButtonKind::Middle => CGMouseButton::Center,
    }
}

/// Event type for a button press or release.
pub fn button_event_type(button: MouseButtonKind, down: bool) -> CGEventType {
    match (button, down) {
        (MouseButtonKind::Left, true) => CGEventType::LeftMouseDown,
        (MouseButtonKind::Left, false) => CGEventType::LeftMouseUp,
        (MouseButtonKind::Right, true) => CGEventType::RightMouseDown,
        (MouseButtonKind::Right, false) => CGEventType::RightMouseUp,
        (MouseButtonKind::Middle, true) => CGEventType::OtherMouseDown,
        (MouseButtonKind::Middle, false) => CGEventType::OtherMouseUp,
    }
}

/// Modifier flag contributed by a held key, if it is a modifier.
pub fn modifier_flag(keycode: u16) -> Option<CGEventFlags> {
    Some(match keycode {
        0x38 | 0x3C => CGEventFlags::CGEventFlagShift,
        0x3B | 0x3E => CGEventFlags::CGEventFlagControl,
        0x3A | 0x3D => CGEventFlags::CGEventFlagAlternate,
        0x37 | 0x36 => CGEventFlags::CGEventFlagCommand,
        0x39 => CGEventFlags::CGEventFlagAlphaShift,
        0x3F => CGEventFlags::CGEventFlagSecondaryFn,
        _ => return None,
    })
}

/// Keys and buttons currently held on behalf of the client.
#[derive(Debug, Default)]
pub struct InputState {
    keys: BTreeSet<u16>,
    buttons: [bool; 3],
}

impl InputState {
    /// Records a key transition; returns false if it does not change state
    /// (repeat press or release of a key that is not held).
    pub fn set_key(&mut self, keycode: u16, down: bool) -> bool {
        if down {
            self.keys.insert(keycode) || modifier_flag(keycode).is_none()
        } else {
            self.keys.remove(&keycode)
        }
    }

    pub fn set_button(&mut self, button: MouseButtonKind, down: bool) -> bool {
        let held = &mut self.buttons[button_index(button)];
        std::mem::replace(held, down) != down
    }

    /// Modifier flags implied by the held keys, applied to every posted event.
    pub fn flags(&self) -> CGEventFlags {
        self.keys.iter().filter_map(|&k| modifier_flag(k)).fold(CGEventFlags::empty(), |acc, f| acc | f)
    }

    /// Event type for a cursor move: dragged while a button is held (left first).
    pub fn move_event(&self) -> (CGEventType, CGMouseButton) {
        match BUTTONS.iter().find(|&&b| self.buttons[button_index(b)]) {
            Some(MouseButtonKind::Left) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
            Some(MouseButtonKind::Right) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
            Some(MouseButtonKind::Middle) => (CGEventType::OtherMouseDragged, CGMouseButton::Center),
            None => (CGEventType::MouseMoved, CGMouseButton::Left),
        }
    }

    /// Clears all state and returns what was held: buttons, then keys with
    /// non-modifiers first so modifiers are released last.
    pub fn take_all(&mut self) -> (Vec<MouseButtonKind>, Vec<u16>) {
        let buttons = BUTTONS.into_iter().filter(|&b| self.buttons[button_index(b)]).collect();
        self.buttons = [false; 3];
        let mut keys: Vec<u16> = std::mem::take(&mut self.keys).into_iter().collect();
        keys.sort_by_key(|&k| modifier_flag(k).is_some());
        (buttons, keys)
    }
}

/// Turns fractional scroll deltas into whole wheel steps, carrying the remainder
/// so slow trackpad scrolling is not lost to rounding.
#[derive(Debug, Default)]
pub struct ScrollAccumulator {
    rest: (f64, f64),
}

impl ScrollAccumulator {
    pub fn add(&mut self, dx: f32, dy: f32) -> (i32, i32) {
        let finite = |v: f32| if v.is_finite() { f64::from(v) } else { 0.0 };
        let x = self.rest.0 + finite(dx);
        let y = self.rest.1 + finite(dy);
        let (ix, iy) = (x.trunc(), y.trunc());
        self.rest = (x - ix, y - iy);
        (ix.clamp(i32::MIN.into(), i32::MAX.into()) as i32, iy.clamp(i32::MIN.into(), i32::MAX.into()) as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: DisplayRect = DisplayRect { x: -1440.0, y: 100.0, width: 1440.0, height: 900.0 };

    #[test]
    fn maps_normalized_to_display_points() {
        assert_eq!(normalized_to_global(RECT, 0.0, 0.0), (-1440.0, 100.0));
        assert_eq!(normalized_to_global(RECT, 0.5, 0.5), (-720.0, 550.0));
        // The far edge and out-of-range values stay on the display.
        assert_eq!(normalized_to_global(RECT, 1.0, 1.0), (-1.0, 999.0));
        assert_eq!(normalized_to_global(RECT, -3.0, f32::NAN), (-1440.0, 100.0));
    }

    #[test]
    fn counts_double_and_triple_clicks() {
        let mut t = ClickTracker::default();
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(t.press(MouseButtonKind::Left, t0, (10.0, 10.0)), 1);
        assert_eq!(t.press(MouseButtonKind::Left, t0 + ms(200), (12.0, 13.0)), 2);
        assert_eq!(t.current(), 2);
        assert_eq!(t.press(MouseButtonKind::Left, t0 + ms(400), (12.0, 13.0)), 3);
        // Too slow, too far, or another button starts over.
        assert_eq!(t.press(MouseButtonKind::Left, t0 + ms(1000), (12.0, 13.0)), 1);
        assert_eq!(t.press(MouseButtonKind::Left, t0 + ms(1100), (20.0, 13.0)), 1);
        assert_eq!(t.press(MouseButtonKind::Right, t0 + ms(1200), (20.0, 13.0)), 1);
    }

    #[test]
    fn tracks_modifier_flags() {
        let mut s = InputState::default();
        assert!(s.set_key(0x38, true)); // shift
        assert!(s.set_key(0x37, true)); // command
        assert!(!s.set_key(0x38, true), "repeated modifier press is ignored");
        assert_eq!(s.flags(), CGEventFlags::CGEventFlagShift | CGEventFlags::CGEventFlagCommand);
        assert!(s.set_key(0x00, true)); // 'a'
        assert!(s.set_key(0x00, true), "key repeat is still delivered");
        assert!(s.set_key(0x38, false));
        assert!(!s.set_key(0x38, false));
        assert_eq!(s.flags(), CGEventFlags::CGEventFlagCommand);
    }

    #[test]
    fn drags_while_button_held() {
        let mut s = InputState::default();
        assert!(matches!(s.move_event().0, CGEventType::MouseMoved));
        assert!(s.set_button(MouseButtonKind::Right, true));
        assert!(!s.set_button(MouseButtonKind::Right, true));
        assert!(matches!(s.move_event().0, CGEventType::RightMouseDragged));
        assert!(s.set_button(MouseButtonKind::Left, true));
        assert!(matches!(s.move_event().0, CGEventType::LeftMouseDragged));
    }

    #[test]
    fn release_all_returns_held_input_modifiers_last() {
        let mut s = InputState::default();
        s.set_key(0x3B, true); // control
        s.set_key(0x08, true); // 'c'
        s.set_button(MouseButtonKind::Middle, true);
        let (buttons, keys) = s.take_all();
        assert_eq!(buttons, vec![MouseButtonKind::Middle]);
        assert_eq!(keys, vec![0x08, 0x3B]);
        assert_eq!(s.flags(), CGEventFlags::empty());
        assert_eq!(s.take_all(), (vec![], vec![]));
    }

    #[test]
    fn scroll_carries_fractions() {
        let mut acc = ScrollAccumulator::default();
        assert_eq!(acc.add(0.4, -0.6), (0, 0));
        assert_eq!(acc.add(0.7, -0.6), (1, -1));
        assert_eq!(acc.add(2.0, f32::INFINITY), (2, 0));
    }
}
