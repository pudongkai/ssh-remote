//! Input injection with CGEvent, posted at the HID level so it behaves like
//! local hardware. Bookkeeping lives in `input_common` and `input_state`;
//! this file only builds and posts events.

use std::time::Instant;

use anyhow::{anyhow, Result};
use core_graphics::display::CGDisplay;
use core_graphics::event::{CGEvent, CGEventTapLocation, CGEventType, CGMouseButton, EventField, ScrollEventUnit};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;
use sshr_proto::{MouseButtonKind, ScrollUnit};

use super::input_state::{button_event_type, cg_button, flags, move_event, ClickTracker};
use super::permissions;
use crate::input_common::{normalized_to_global, DisplayRect, InputState, ScrollAccumulator};
use crate::platform::{InputEvent, InputInjector, SelectedDisplay};

pub struct MacInjector {
    rect: DisplayRect,
    state: InputState,
    clicks: ClickTracker,
    pixel_scroll: ScrollAccumulator,
    line_scroll: ScrollAccumulator,
    /// Last cursor position we posted, in global points.
    pos: (f64, f64),
}

/// Global bounds of a display in points.
pub fn display_rect(display_id: u32) -> DisplayRect {
    let b = CGDisplay::new(display_id).bounds();
    DisplayRect { x: b.origin.x, y: b.origin.y, width: b.size.width, height: b.size.height }
}

// A fresh source per event keeps the injector `Send` (CGEventSource is a
// thread-affine CF object) and is cheap.
fn source() -> Result<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState).map_err(|()| anyhow!("CGEventSourceCreate failed"))
}

fn current_cursor() -> Option<(f64, f64)> {
    let p = CGEvent::new(source().ok()?).ok()?.location();
    Some((p.x, p.y))
}

impl MacInjector {
    pub fn new(selected: &SelectedDisplay) -> Self {
        let rect = display_rect(selected.info.id);
        if !permissions::accessibility_trusted() {
            tracing::warn!("accessibility permission missing; injected input will be ignored by the system");
        }
        tracing::info!(display = selected.index, id = selected.info.id, ?rect, "input injector ready");
        let pos = current_cursor().unwrap_or((rect.x, rect.y));
        MacInjector {
            rect,
            state: InputState::default(),
            clicks: ClickTracker::default(),
            pixel_scroll: ScrollAccumulator::default(),
            line_scroll: ScrollAccumulator::default(),
            pos,
        }
    }

    fn post_mouse(&self, kind: CGEventType, button: CGMouseButton, click_state: Option<i64>) -> Result<()> {
        let at = CGPoint::new(self.pos.0, self.pos.1);
        let event = CGEvent::new_mouse_event(source()?, kind, at, button)
            .map_err(|()| anyhow!("CGEventCreateMouseEvent failed"))?;
        if let Some(n) = click_state {
            event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, n);
        }
        event.set_flags(flags(&self.state));
        event.post(CGEventTapLocation::HID);
        Ok(())
    }

    fn mouse_move(&mut self, x: f32, y: f32) -> Result<()> {
        self.pos = normalized_to_global(self.rect, x, y);
        let (kind, button) = move_event(&self.state);
        self.post_mouse(kind, button, None)
    }

    fn mouse_button(&mut self, button: MouseButtonKind, down: bool) -> Result<()> {
        if !self.state.set_button(button, down) {
            return Ok(());
        }
        let clicks = if down { self.clicks.press(button, Instant::now(), self.pos) } else { self.clicks.current() };
        self.post_mouse(button_event_type(button, down), cg_button(button), Some(clicks))
    }

    fn scroll(&mut self, dx: f32, dy: f32, unit: ScrollUnit) -> Result<()> {
        let (acc, cg_unit) = match unit {
            ScrollUnit::Pixel => (&mut self.pixel_scroll, ScrollEventUnit::PIXEL),
            ScrollUnit::Line => (&mut self.line_scroll, ScrollEventUnit::LINE),
        };
        let (x, y) = acc.add(dx, dy);
        if x == 0 && y == 0 {
            return Ok(());
        }
        // Wraps CGEventCreateScrollWheelEvent2; wheel 1 is vertical, wheel 2 horizontal.
        let event = CGEvent::new_scroll_event(source()?, cg_unit, 2, y, x, 0)
            .map_err(|()| anyhow!("CGEventCreateScrollWheelEvent2 failed"))?;
        event.set_location(CGPoint::new(self.pos.0, self.pos.1));
        event.set_flags(flags(&self.state));
        event.post(CGEventTapLocation::HID);
        Ok(())
    }

    fn key(&mut self, keycode: u16, down: bool) -> Result<()> {
        if !self.state.set_key(keycode, down) {
            return Ok(());
        }
        let event = CGEvent::new_keyboard_event(source()?, keycode, down)
            .map_err(|()| anyhow!("CGEventCreateKeyboardEvent failed"))?;
        // Flags reflect the state after this transition, as hardware events do.
        event.set_flags(flags(&self.state));
        event.post(CGEventTapLocation::HID);
        Ok(())
    }
}

impl InputInjector for MacInjector {
    fn inject(&mut self, event: InputEvent) -> Result<()> {
        match event {
            InputEvent::MouseMove { x, y } => self.mouse_move(x, y),
            InputEvent::MouseButton { button, down } => self.mouse_button(button, down),
            InputEvent::Scroll { dx, dy, unit } => self.scroll(dx, dy, unit),
            InputEvent::Key { keycode, down } => self.key(keycode, down),
        }
    }

    fn release_all(&mut self) {
        let (buttons, keys) = self.state.take_all();
        if buttons.is_empty() && keys.is_empty() {
            return;
        }
        tracing::info!(?buttons, ?keys, "releasing held input");
        for button in buttons {
            // State is already cleared; post the release directly.
            if let Err(e) = self.post_mouse(button_event_type(button, false), cg_button(button), Some(self.clicks.current())) {
                tracing::warn!(error = %e, ?button, "button release failed");
            }
        }
        for keycode in keys {
            let result = source().and_then(|src| {
                CGEvent::new_keyboard_event(src, keycode, false).map_err(|()| anyhow!("CGEventCreateKeyboardEvent failed"))
            });
            match result {
                Ok(event) => event.post(CGEventTapLocation::HID),
                Err(e) => tracing::warn!(error = %e, keycode, "key release failed"),
            }
        }
    }
}
