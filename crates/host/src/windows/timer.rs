//! System timer resolution. Waits are rounded up to it, and the default of
//! about 15.6 ms is too coarse for frame intervals.

use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod, TIMERR_NOERROR};

const PERIOD_MS: u32 = 1;

/// Keeps the timer resolution at 1 ms while alive.
pub struct FineTimer {
    active: bool,
}

impl FineTimer {
    pub fn start() -> Self {
        // SAFETY: plain call; undone in `drop`.
        let active = unsafe { timeBeginPeriod(PERIOD_MS) } == TIMERR_NOERROR;
        if !active {
            tracing::debug!("1 ms timer resolution not available");
        }
        FineTimer { active }
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: matches the successful `timeBeginPeriod` in `start`.
            unsafe { timeEndPeriod(PERIOD_MS) };
        }
    }
}
