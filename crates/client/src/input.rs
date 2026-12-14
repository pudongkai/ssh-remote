//! Translates winit input events into protocol messages.

use sshr_proto::{Message, MouseButtonKind, Os, ScrollUnit};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta};
use winit::platform::scancode::PhysicalKeyExtScancode;

/// Key press/release as a macOS virtual keycode. Auto-repeat arrives as
/// another press, which the remote treats as a repeat. Keys without a
/// scancode or without a mac counterpart are ignored.
pub fn key_message(event: &KeyEvent) -> Option<Message> {
    let Some(code) = event.physical_key.to_scancode() else {
        tracing::debug!(key = ?event.physical_key, "key has no scancode, ignored");
        return None;
    };
    let Some(keycode) = mac_keycode(code, Os::current()) else {
        tracing::debug!(code, "key has no mac keycode, ignored");
        return None;
    };
    Some(Message::Key { keycode, down: event.state == ElementState::Pressed })
}

/// The mac keycode for winit's scancode: on macOS the scancode already is
/// one; on Windows it is a PC scancode (extended keys as `0xE0xx`) looked
/// up in the shared table.
fn mac_keycode(scancode: u32, os: Os) -> Option<u16> {
    match os {
        Os::Windows => sshr_proto::keymap::win_scancode_to_mac(scancode),
        _ => u16::try_from(scancode).ok(),
    }
}

/// macOS virtual keycodes of the swapped modifiers.
const KVK_COMMAND: u16 = 0x37;
const KVK_RIGHT_COMMAND: u16 = 0x36;
const KVK_CONTROL: u16 = 0x3B;
const KVK_RIGHT_CONTROL: u16 = 0x3E;

/// Whether Ctrl and Cmd/Win trade places: only between a Mac and a Windows
/// end, so each user keeps their own shortcut habits (Cmd+C on a Mac
/// controlling Windows, Ctrl+C on Windows controlling a Mac).
pub fn modifiers_swapped(client_os: Os, host_os: Os, enabled: bool) -> bool {
    enabled && matches!((client_os, host_os), (Os::MacOs, Os::Windows) | (Os::Windows, Os::MacOs))
}

/// Swaps Command and Control (left with left, right with right) in a macOS
/// keycode when `modifiers_swapped` says so. The swap is its own inverse, so
/// the same mapping serves both directions; Option/Alt and Shift never change.
pub fn swap_modifiers(keycode: u16, client_os: Os, host_os: Os, enabled: bool) -> u16 {
    if !modifiers_swapped(client_os, host_os, enabled) {
        return keycode;
    }
    match keycode {
        KVK_COMMAND => KVK_CONTROL,
        KVK_CONTROL => KVK_COMMAND,
        KVK_RIGHT_COMMAND => KVK_RIGHT_CONTROL,
        KVK_RIGHT_CONTROL => KVK_RIGHT_COMMAND,
        other => other,
    }
}

pub fn button_message(button: MouseButton, state: ElementState) -> Option<Message> {
    let button = match button {
        MouseButton::Left => MouseButtonKind::Left,
        MouseButton::Right => MouseButtonKind::Right,
        MouseButton::Middle => MouseButtonKind::Middle,
        _ => return None,
    };
    Some(Message::MouseButton { button, down: state == ElementState::Pressed })
}

/// Pixel deltas are converted from physical pixels to points, the unit the
/// remote uses for pixel scrolling.
pub fn scroll_message(delta: MouseScrollDelta, scale_factor: f64) -> Message {
    match delta {
        MouseScrollDelta::LineDelta(dx, dy) => Message::Scroll { dx, dy, unit: ScrollUnit::Line },
        MouseScrollDelta::PixelDelta(p) => Message::Scroll {
            dx: (p.x / scale_factor) as f32,
            dy: (p.y / scale_factor) as f32,
            unit: ScrollUnit::Pixel,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::dpi::PhysicalPosition;

    #[test]
    fn buttons() {
        assert_eq!(
            button_message(MouseButton::Left, ElementState::Pressed),
            Some(Message::MouseButton { button: MouseButtonKind::Left, down: true })
        );
        assert_eq!(
            button_message(MouseButton::Middle, ElementState::Released),
            Some(Message::MouseButton { button: MouseButtonKind::Middle, down: false })
        );
        assert_eq!(button_message(MouseButton::Back, ElementState::Pressed), None);
    }

    const KVK_OPTION: u16 = 0x3A;
    const KVK_SHIFT: u16 = 0x38;
    const KVK_ANSI_C: u16 = 0x08;

    #[test]
    fn swap_between_mac_and_windows() {
        for (client, host) in [(Os::MacOs, Os::Windows), (Os::Windows, Os::MacOs)] {
            assert_eq!(swap_modifiers(KVK_COMMAND, client, host, true), KVK_CONTROL);
            assert_eq!(swap_modifiers(KVK_CONTROL, client, host, true), KVK_COMMAND);
            assert_eq!(swap_modifiers(KVK_RIGHT_COMMAND, client, host, true), KVK_RIGHT_CONTROL);
            assert_eq!(swap_modifiers(KVK_RIGHT_CONTROL, client, host, true), KVK_RIGHT_COMMAND);
            for key in [KVK_OPTION, KVK_SHIFT, KVK_ANSI_C] {
                assert_eq!(swap_modifiers(key, client, host, true), key);
            }
        }
    }

    #[test]
    fn no_swap_on_same_system_unknown_system_or_when_disabled() {
        let cases = [
            (Os::MacOs, Os::MacOs, true),
            (Os::Windows, Os::Windows, true),
            (Os::MacOs, Os::Other, true),
            (Os::Other, Os::MacOs, true),
            (Os::MacOs, Os::Windows, false),
            (Os::Windows, Os::MacOs, false),
        ];
        for (client, host, enabled) in cases {
            for key in [KVK_COMMAND, KVK_CONTROL, KVK_RIGHT_COMMAND, KVK_RIGHT_CONTROL, KVK_OPTION, KVK_ANSI_C] {
                assert_eq!(swap_modifiers(key, client, host, enabled), key, "{client:?} -> {host:?} enabled={enabled}");
            }
        }
    }

    #[test]
    fn scancodes_become_mac_keycodes() {
        assert_eq!(mac_keycode(KVK_ANSI_C as u32, Os::MacOs), Some(KVK_ANSI_C));
        assert_eq!(mac_keycode(0x1_0000, Os::MacOs), None);
        // PC scancodes: C, left Ctrl, right Ctrl (extended), left Win (extended).
        assert_eq!(mac_keycode(0x2E, Os::Windows), Some(KVK_ANSI_C));
        assert_eq!(mac_keycode(0x1D, Os::Windows), Some(KVK_CONTROL));
        assert_eq!(mac_keycode(0xE01D, Os::Windows), Some(KVK_RIGHT_CONTROL));
        assert_eq!(mac_keycode(0xE05B, Os::Windows), Some(KVK_COMMAND));
        assert_eq!(mac_keycode(0xE0FF, Os::Windows), None);
    }

    #[test]
    fn scroll_units() {
        assert_eq!(
            scroll_message(MouseScrollDelta::LineDelta(1.0, -2.0), 2.0),
            Message::Scroll { dx: 1.0, dy: -2.0, unit: ScrollUnit::Line }
        );
        assert_eq!(
            scroll_message(MouseScrollDelta::PixelDelta(PhysicalPosition::new(4.0, -10.0)), 2.0),
            Message::Scroll { dx: 2.0, dy: -5.0, unit: ScrollUnit::Pixel }
        );
    }
}
