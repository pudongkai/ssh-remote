//! `--headless --frames N`: decode N frames without a window, for automated tests.

use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;

use crate::session::{EndReason, Event, Session};

/// Gives up if N frames have not been decoded by then.
pub const HEADLESS_TIMEOUT: Duration = Duration::from_secs(30);

/// Waits for `frames` decoded frames, then stops the session. Returns true on success.
pub fn run(session: Session, events: Receiver<Event>, frames: u64) -> bool {
    let deadline = Instant::now() + HEADLESS_TIMEOUT;
    let mut decoded = 0u64;
    let outcome: Result<(), String> = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match events.recv_timeout(left) {
            Ok(Event::Frame(seq)) => {
                decoded += 1;
                tracing::debug!(seq, decoded, "frame decoded");
                if decoded >= frames {
                    break Ok(());
                }
            }
            Ok(Event::Ended(reason)) => break Err(format!("session ended early: {reason}")),
            Ok(Event::Connected(_) | Event::Rtt(_) | Event::Notice(_)) => {}
            Err(_) => break Err(format!("timed out after {}s", HEADLESS_TIMEOUT.as_secs())),
        }
    };
    let reason = session.stop();
    match outcome {
        Ok(()) if reason == EndReason::LocalQuit => {
            tracing::info!(decoded, "headless run finished");
            true
        }
        Ok(()) => {
            tracing::error!(decoded, %reason, "frames decoded but shutdown was not clean");
            false
        }
        Err(e) => {
            tracing::error!(decoded, wanted = frames, "{e}");
            false
        }
    }
}
