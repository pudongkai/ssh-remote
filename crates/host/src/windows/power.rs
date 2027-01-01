//! Display power for a session. `SetThreadExecutionState` applies to the
//! calling thread, so a dedicated thread holds the request for as long as
//! the session lasts and clears it on the same thread. That thread owns no
//! windows, so it also sends the wake-up input from the input desktop.

use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sshr_proto::crossbeam_channel::{self, Sender};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
use windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_MOVE;

use super::desktop::InputDesktop;
use super::displays;
use super::input::{mouse_input, send};

/// How long to wait for monitors to show up after waking them.
const WAKE_WAIT: Duration = Duration::from_secs(3);
const WAKE_POLL: Duration = Duration::from_millis(50);

/// Lets the display idle off again when dropped.
pub struct DisplayAwake {
    release: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for DisplayAwake {
    fn drop(&mut self) {
        drop(self.release.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Wakes the display, keeps the display and system from idling off until
/// the guard drops, and waits briefly for monitors to come back.
pub fn keep_display_awake() -> DisplayAwake {
    let (release, released) = crossbeam_channel::bounded::<()>(0);
    let (woke, wait_woken) = crossbeam_channel::bounded::<()>(1);
    let thread = thread::Builder::new()
        .name("display-awake".into())
        .spawn(move || {
            // SAFETY: plain calls; the state belongs to this thread.
            let previous = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
            if previous.0 == 0 {
                tracing::warn!("cannot keep the display awake");
            }
            wake_display();
            let _ = woke.send(());
            let _ = released.recv();
            // SAFETY: as above.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        })
        .map_err(|e| tracing::warn!(error = %e, "cannot start display-awake thread"))
        .ok();
    let _ = wait_woken.recv_timeout(WAKE_WAIT);
    wait_for_monitor();
    DisplayAwake { release: Some(release), thread }
}

/// A display that already turned off stays off for `ES_DISPLAY_REQUIRED`
/// alone; a zero-distance mouse move counts as user input and turns it on.
/// It is sent from the input desktop so it also reaches the lock screen
/// (when the host runs as SYSTEM); the calling thread must own no windows.
fn wake_display() {
    let mut desktop = InputDesktop::for_current_thread();
    let _ = desktop.attach();
    if send(&[mouse_input(MOUSEEVENTF_MOVE, 0, 0, 0)]) != 1 {
        tracing::debug!("wake input not sent (secure desktop or another session)");
    }
}

fn wait_for_monitor() {
    let start = Instant::now();
    while displays::monitors().is_empty() {
        if start.elapsed() >= WAKE_WAIT {
            tracing::warn!("no monitor after waking the display");
            return;
        }
        thread::sleep(WAKE_POLL);
    }
}
