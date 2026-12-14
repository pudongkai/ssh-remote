//! OS-independent input bookkeeping shared by the injectors: mapping 0..1
//! coordinates onto a display, held keys and buttons for `release_all`, and
//! scroll remainders. Nothing here touches the OS, so it is unit tested on
//! every platform.

use std::collections::BTreeSet;

use sshr_proto::{MouseButtonKind, Os};

/// A display rectangle in the injector's global coordinates (points on
/// macOS, physical desktop pixels on Windows).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Maps 0..1 coordinates on the display to global coordinates. Out-of-range
/// input is clamped so the cursor never leaves the selected display.
pub fn normalized_to_global(rect: DisplayRect, x: f32, y: f32) -> (f64, f64) {
    let clamp = |v: f32, len: f64| {
        let v = if v.is_finite() { f64::from(v).clamp(0.0, 1.0) } else { 0.0 };
        (v * len).min((len - 1.0).max(0.0))
    };
    (rect.x + clamp(x, rect.width), rect.y + clamp(y, rect.height))
}

/// Whether a mac keycode is a modifier (Command, Shift, Caps Lock, Option,
/// Control, Fn and their right-hand variants). Modifiers have no auto-repeat
/// and are released last.
pub fn is_modifier(keycode: u16) -> bool {
    (0x36..=0x3F).contains(&keycode)
}

/// Mac keycode of Caps Lock.
pub const CAPS_LOCK: u16 = 0x39;

/// Caps Lock transitions to inject for one client Caps Lock event, and the
/// host's Caps state afterwards (only tracked for a Windows client on a Mac
/// host). Controllers report the key differently: a Mac sends down when Caps
/// turns on and up when it turns off; Windows sends down+up for every press.
/// Injectors expect their own platform's convention, so mixed pairs are
/// converted; the same OS on both ends passes through unchanged.
pub fn caps_lock_keys(client: Os, host: Os, down: bool, on: bool) -> (&'static [bool], bool) {
    const PRESS: &[bool] = &[true, false];
    match (client, host) {
        // Every Mac transition is one toggle: a full Windows key press.
        (Os::MacOs, Os::Windows) => (PRESS, on),
        // A Windows press toggles; tell the Mac injector the new state.
        (Os::Windows, Os::MacOs) if down => {
            let on = !on;
            (if on { &[true] } else { &[false] }, on)
        }
        (Os::Windows, Os::MacOs) => (&[], on),
        _ => (if down { &[true] } else { &[false] }, on),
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

/// Keys (mac keycodes) and buttons currently held on behalf of the client.
#[derive(Debug, Default)]
pub struct InputState {
    keys: BTreeSet<u16>,
    buttons: [bool; 3],
}

impl InputState {
    /// Records a key transition; returns false if it does not change state
    /// (repeat press of a modifier or release of a key that is not held).
    pub fn set_key(&mut self, keycode: u16, down: bool) -> bool {
        if down {
            self.keys.insert(keycode) || !is_modifier(keycode)
        } else {
            self.keys.remove(&keycode)
        }
    }

    pub fn set_button(&mut self, button: MouseButtonKind, down: bool) -> bool {
        let held = &mut self.buttons[button_index(button)];
        std::mem::replace(held, down) != down
    }

    /// Keys held right now, in keycode order.
    pub fn keys(&self) -> impl Iterator<Item = u16> + '_ {
        self.keys.iter().copied()
    }

    /// The button a cursor move drags with, if any (left first).
    pub fn dragging(&self) -> Option<MouseButtonKind> {
        BUTTONS.into_iter().find(|&b| self.buttons[button_index(b)])
    }

    /// Clears all state and returns what was held: buttons, then keys with
    /// non-modifiers first so modifiers are released last.
    pub fn take_all(&mut self) -> (Vec<MouseButtonKind>, Vec<u16>) {
        let buttons = BUTTONS.into_iter().filter(|&b| self.buttons[button_index(b)]).collect();
        self.buttons = [false; 3];
        let mut keys: Vec<u16> = std::mem::take(&mut self.keys).into_iter().collect();
        keys.sort_by_key(|&k| is_modifier(k));
        (buttons, keys)
    }
}

/// Turns fractional scroll deltas into whole steps, carrying the remainder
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
    fn tracks_held_keys() {
        let mut s = InputState::default();
        assert!(s.set_key(0x38, true)); // shift
        assert!(s.set_key(0x37, true)); // command
        assert!(!s.set_key(0x38, true), "repeated modifier press is ignored");
        assert!(s.set_key(0x00, true)); // 'a'
        assert!(s.set_key(0x00, true), "key repeat is still delivered");
        assert_eq!(s.keys().collect::<Vec<_>>(), vec![0x00, 0x37, 0x38]);
        assert!(s.set_key(0x38, false));
        assert!(!s.set_key(0x38, false));
        assert_eq!(s.keys().collect::<Vec<_>>(), vec![0x00, 0x37]);
    }

    #[test]
    fn modifiers_are_the_0x36_to_0x3f_block() {
        for k in [0x36, 0x37, 0x38, 0x39, 0x3A, 0x3B, 0x3C, 0x3D, 0x3E, 0x3F] {
            assert!(is_modifier(k), "{k:#04x}");
        }
        for k in [0x00, 0x35, 0x40, 0x7E] {
            assert!(!is_modifier(k), "{k:#04x}");
        }
    }

    #[test]
    fn drags_with_held_button_left_first() {
        let mut s = InputState::default();
        assert_eq!(s.dragging(), None);
        assert!(s.set_button(MouseButtonKind::Right, true));
        assert!(!s.set_button(MouseButtonKind::Right, true));
        assert_eq!(s.dragging(), Some(MouseButtonKind::Right));
        assert!(s.set_button(MouseButtonKind::Left, true));
        assert_eq!(s.dragging(), Some(MouseButtonKind::Left));
        assert!(s.set_button(MouseButtonKind::Left, false));
        assert!(!s.set_button(MouseButtonKind::Left, false));
        assert_eq!(s.dragging(), Some(MouseButtonKind::Right));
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
        assert_eq!(s.keys().count(), 0);
        assert_eq!(s.take_all(), (vec![], vec![]));
    }

    #[test]
    fn caps_lock_same_os_passes_through() {
        for os in [Os::MacOs, Os::Windows] {
            assert_eq!(caps_lock_keys(os, os, true, false), (&[true][..], false));
            assert_eq!(caps_lock_keys(os, os, false, false), (&[false][..], false));
        }
    }

    #[test]
    fn caps_lock_from_mac_to_windows_presses_once_per_transition() {
        assert_eq!(caps_lock_keys(Os::MacOs, Os::Windows, true, false), (&[true, false][..], false));
        assert_eq!(caps_lock_keys(Os::MacOs, Os::Windows, false, false), (&[true, false][..], false));
    }

    #[test]
    fn caps_lock_from_windows_to_mac_toggles_on_press() {
        let (keys, on) = caps_lock_keys(Os::Windows, Os::MacOs, true, false);
        assert_eq!((keys, on), (&[true][..], true));
        assert_eq!(caps_lock_keys(Os::Windows, Os::MacOs, false, on), (&[][..], true));
        let (keys, on) = caps_lock_keys(Os::Windows, Os::MacOs, true, on);
        assert_eq!((keys, on), (&[false][..], false));
        assert_eq!(caps_lock_keys(Os::Windows, Os::MacOs, false, on), (&[][..], false));
    }

    #[test]
    fn scroll_carries_fractions() {
        let mut acc = ScrollAccumulator::default();
        assert_eq!(acc.add(0.4, -0.6), (0, 0));
        assert_eq!(acc.add(0.7, -0.6), (1, -1));
        assert_eq!(acc.add(2.0, f32::INFINITY), (2, 0));
    }
}
