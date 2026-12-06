//! Display power for a session: a sleeping display drops out of the active
//! display list and cannot be captured, so a session wakes it first and keeps
//! it from idling off while the session lasts.

use std::thread;
use std::time::{Duration, Instant};

use core_foundation::base::TCFType;
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::display::CGDisplay;

type IOPMAssertionID = u32;
type IOReturn = i32;

const IO_RETURN_SUCCESS: IOReturn = 0;
/// `kIOPMUserActiveLocal`: as if someone touched the local keyboard or mouse.
const USER_ACTIVE_LOCAL: u32 = 0;
/// `kIOPMAssertionLevelOn`.
const ASSERTION_LEVEL_ON: u32 = 255;
/// `kIOPMAssertPreventUserIdleDisplaySleep`.
const PREVENT_DISPLAY_SLEEP: &str = "PreventUserIdleDisplaySleep";
const ASSERTION_NAME: &str = "sshr remote session";

/// How long to wait for a woken display to show up as active.
const WAKE_WAIT: Duration = Duration::from_secs(3);
const WAKE_POLL: Duration = Duration::from_millis(50);

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionDeclareUserActivity(name: CFStringRef, user_type: u32, id: *mut IOPMAssertionID) -> IOReturn;
    fn IOPMAssertionCreateWithName(
        kind: CFStringRef,
        level: u32,
        name: CFStringRef,
        id: *mut IOPMAssertionID,
    ) -> IOReturn;
    fn IOPMAssertionRelease(id: IOPMAssertionID) -> IOReturn;
}

/// Releases the held power assertions on drop.
pub struct DisplayAwake {
    assertions: Vec<IOPMAssertionID>,
}

impl Drop for DisplayAwake {
    fn drop(&mut self) {
        for id in self.assertions.drain(..) {
            // SAFETY: `id` came from a successful assertion call and is released once.
            unsafe { IOPMAssertionRelease(id) };
        }
    }
}

/// Wakes the displays, keeps them from idle sleep until the guard drops, and
/// waits briefly for a sleeping display to become active again.
pub fn keep_display_awake() -> DisplayAwake {
    let name = CFString::new(ASSERTION_NAME);
    let mut assertions = Vec::new();
    let mut activity = 0;
    // SAFETY: valid CFString and out-pointer to a live local.
    match unsafe { IOPMAssertionDeclareUserActivity(name.as_concrete_TypeRef(), USER_ACTIVE_LOCAL, &mut activity) } {
        IO_RETURN_SUCCESS => assertions.push(activity),
        rc => tracing::warn!(rc, "cannot declare user activity; the display may stay asleep"),
    }
    let kind = CFString::new(PREVENT_DISPLAY_SLEEP);
    let mut prevent = 0;
    // SAFETY: valid CFStrings and out-pointer to a live local.
    match unsafe {
        IOPMAssertionCreateWithName(kind.as_concrete_TypeRef(), ASSERTION_LEVEL_ON, name.as_concrete_TypeRef(), &mut prevent)
    } {
        IO_RETURN_SUCCESS => assertions.push(prevent),
        rc => tracing::warn!(rc, "cannot prevent display sleep"),
    }
    wait_for_active_display();
    DisplayAwake { assertions }
}

fn wait_for_active_display() {
    let start = Instant::now();
    let mut was_asleep = false;
    loop {
        if CGDisplay::active_displays().is_ok_and(|ids| !ids.is_empty()) {
            if was_asleep {
                tracing::info!(waited_ms = start.elapsed().as_millis() as u64, "display woke up");
            }
            return;
        }
        was_asleep = true;
        if start.elapsed() >= WAKE_WAIT {
            tracing::warn!("no active display after waking");
            return;
        }
        thread::sleep(WAKE_POLL);
    }
}
