//! Latest-frame slot: capture overwrites, the encoder takes. Older frames are
//! dropped so a slow encoder or link never builds up latency.

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::RawFrame;

#[derive(Default)]
struct State {
    frame: Option<RawFrame>,
    woken: bool,
    closed: bool,
}

/// Shared between one capture source and one encoder thread (wrap in `Arc`).
#[derive(Default)]
pub struct FrameSlot {
    state: Mutex<State>,
    ready: Condvar,
}

/// Result of waiting on the slot.
#[derive(Debug)]
pub enum SlotWait {
    Frame(RawFrame),
    /// Also after `FrameSlot::wake`.
    Timeout,
    Closed,
}

impl FrameSlot {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stores `frame`, replacing any frame not yet taken. Never blocks on the encoder.
    pub fn put(&self, mut frame: RawFrame) {
        let mut state = self.lock();
        if state.closed {
            return;
        }
        if let Some(old) = &state.frame {
            frame.replace(old);
        }
        state.frame = Some(frame);
        drop(state);
        self.ready.notify_one();
    }

    /// Waits up to `timeout` for a frame and takes it.
    pub fn take_timeout(&self, timeout: Duration) -> SlotWait {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        loop {
            if state.closed {
                return SlotWait::Closed;
            }
            if let Some(frame) = state.frame.take() {
                return SlotWait::Frame(frame);
            }
            if std::mem::take(&mut state.woken) {
                return SlotWait::Timeout;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return SlotWait::Timeout;
            }
            state = self.ready.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Ends the current wait, or the next one, early.
    pub fn wake(&self) {
        self.lock().woken = true;
        self.ready.notify_all();
    }

    /// Wakes the encoder and makes every later wait return `Closed`.
    pub fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.frame = None;
        drop(state);
        self.ready.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::PixelFormat;
    use std::sync::Arc;

    fn frame(ts: u64) -> RawFrame {
        RawFrame::new(2, 2, PixelFormat::I420, vec![0; 6], ts).unwrap()
    }

    #[test]
    fn keeps_only_latest() {
        let slot = FrameSlot::new();
        slot.put(frame(1));
        slot.put(frame(2));
        match slot.take_timeout(Duration::ZERO) {
            SlotWait::Frame(f) => assert_eq!(f.capture_ts_us, 2),
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(slot.take_timeout(Duration::from_millis(5)), SlotWait::Timeout));
    }

    #[test]
    fn replaced_major_change_keeps_frame_major() {
        let slot = FrameSlot::new();
        slot.put(frame(1));
        slot.put(RawFrame { minor_change: true, ..frame(2) });
        match slot.take_timeout(Duration::ZERO) {
            SlotWait::Frame(f) => assert!(!f.minor_change),
            other => panic!("unexpected {other:?}"),
        }
        slot.put(RawFrame { minor_change: true, ..frame(3) });
        slot.put(RawFrame { minor_change: true, ..frame(4) });
        match slot.take_timeout(Duration::ZERO) {
            SlotWait::Frame(f) => assert!(f.minor_change),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn wake_ends_one_wait() {
        let slot = FrameSlot::new();
        slot.wake();
        let start = Instant::now();
        assert!(matches!(slot.take_timeout(Duration::from_secs(10)), SlotWait::Timeout));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(matches!(slot.take_timeout(Duration::from_millis(5)), SlotWait::Timeout));
        assert!(start.elapsed() >= Duration::from_millis(5));
    }

    #[test]
    fn close_wakes_waiter() {
        let slot = Arc::new(FrameSlot::new());
        let waiter = {
            let slot = slot.clone();
            std::thread::spawn(move || slot.take_timeout(Duration::from_secs(10)))
        };
        std::thread::sleep(Duration::from_millis(20));
        slot.close();
        assert!(matches!(waiter.join().unwrap(), SlotWait::Closed));
        slot.put(frame(3));
        assert!(matches!(slot.take_timeout(Duration::ZERO), SlotWait::Closed));
    }
}
