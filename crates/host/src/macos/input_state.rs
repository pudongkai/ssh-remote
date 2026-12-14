//! CGEvent-specific input bookkeeping: multi-click detection, event types
//! and modifier flags. The OS-independent parts live in `input_common`.

use std::time::{Duration, Instant};

use core_graphics::event::{CGEventFlags, CGEventType, CGMouseButton};
use sshr_proto::MouseButtonKind;

use crate::input_common::InputState;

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

/// Modifier flags implied by the held keys, applied to every posted event.
pub fn flags(state: &InputState) -> CGEventFlags {
    state.keys().filter_map(modifier_flag).fold(CGEventFlags::empty(), |acc, f| acc | f)
}

/// Event type for a cursor move: dragged while a button is held (left first).
pub fn move_event(state: &InputState) -> (CGEventType, CGMouseButton) {
    match state.dragging() {
        Some(MouseButtonKind::Left) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
        Some(MouseButtonKind::Right) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
        Some(MouseButtonKind::Middle) => (CGEventType::OtherMouseDragged, CGMouseButton::Center),
        None => (CGEventType::MouseMoved, CGMouseButton::Left),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(flags(&s), CGEventFlags::CGEventFlagShift | CGEventFlags::CGEventFlagCommand);
        assert!(s.set_key(0x00, true)); // 'a'
        assert!(s.set_key(0x38, false));
        assert_eq!(flags(&s), CGEventFlags::CGEventFlagCommand);
        s.take_all();
        assert_eq!(flags(&s), CGEventFlags::empty());
    }

    #[test]
    fn drags_while_button_held() {
        let mut s = InputState::default();
        assert!(matches!(move_event(&s).0, CGEventType::MouseMoved));
        s.set_button(MouseButtonKind::Right, true);
        assert!(matches!(move_event(&s).0, CGEventType::RightMouseDragged));
        s.set_button(MouseButtonKind::Left, true);
        assert!(matches!(move_event(&s).0, CGEventType::LeftMouseDragged));
    }
}
