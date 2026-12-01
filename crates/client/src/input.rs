//! Translates winit input events into protocol messages.

use sshr_proto::{Message, MouseButtonKind, ScrollUnit};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta};
use winit::platform::scancode::PhysicalKeyExtScancode;

/// Key press/release as a macOS virtual keycode. Auto-repeat arrives as
/// another press, which the remote treats as a repeat. Keys without a
/// scancode are ignored.
pub fn key_message(event: &KeyEvent) -> Option<Message> {
    let Some(code) = event.physical_key.to_scancode() else {
        tracing::debug!(key = ?event.physical_key, "key has no scancode, ignored");
        return None;
    };
    let Ok(keycode) = u16::try_from(code) else {
        tracing::debug!(code, "scancode out of range, ignored");
        return None;
    };
    Some(Message::Key { keycode, down: event.state == ElementState::Pressed })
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
