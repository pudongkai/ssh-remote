//! Caps Lock on a Mac controller. winit reports no key events for it on
//! macOS, so its state is read from AppKit and each change is sent the way
//! a Mac reports the key: down when Caps turns on, up when it turns off.
//! The host converts that to its own convention.

use sshr_proto::Message;

/// macOS virtual keycode of Caps Lock.
const KVK_CAPS_LOCK: u16 = 0x39;

/// Whether Caps Lock is on; `None` where winit reports the key itself.
#[cfg(target_os = "macos")]
pub fn caps_lock_on() -> Option<bool> {
    use objc2::msg_send;
    use objc2::runtime::AnyClass;
    /// `NSEventModifierFlagCapsLock`.
    const CAPS_LOCK_FLAG: usize = 1 << 16;
    let class = AnyClass::get(c"NSEvent")?;
    // SAFETY: `+[NSEvent modifierFlags]` takes no arguments and returns an NSUInteger.
    let flags: usize = unsafe { msg_send![class, modifierFlags] };
    Some(flags & CAPS_LOCK_FLAG != 0)
}

#[cfg(not(target_os = "macos"))]
pub fn caps_lock_on() -> Option<bool> {
    None
}

/// Turns Caps Lock readings into key messages for the remote.
#[derive(Debug, Default)]
pub struct CapsLockSync {
    last: Option<bool>,
}

impl CapsLockSync {
    /// Takes `on` as the starting state without sending anything: a change
    /// made while another window had focus was not meant for the remote.
    pub fn reset(&mut self, on: bool) {
        self.last = Some(on);
    }

    /// The key message for a change since the last reading, if any.
    pub fn update(&mut self, on: bool) -> Option<Message> {
        let last = self.last.replace(on);
        (last.is_some_and(|last| last != on)).then_some(Message::Key { keycode: KVK_CAPS_LOCK, down: on })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(down: bool) -> Option<Message> {
        Some(Message::Key { keycode: KVK_CAPS_LOCK, down })
    }

    #[test]
    fn first_reading_only_sets_the_baseline() {
        let mut sync = CapsLockSync::default();
        assert_eq!(sync.update(true), None);
        assert_eq!(sync.update(true), None);
    }

    #[test]
    fn each_change_sends_down_when_on_and_up_when_off() {
        let mut sync = CapsLockSync::default();
        sync.reset(false);
        assert_eq!(sync.update(true), key(true));
        assert_eq!(sync.update(true), None);
        assert_eq!(sync.update(false), key(false));
    }

    #[test]
    fn reset_swallows_a_change_made_elsewhere() {
        let mut sync = CapsLockSync::default();
        sync.reset(false);
        sync.reset(true);
        assert_eq!(sync.update(true), None);
    }
}
