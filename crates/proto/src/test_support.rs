//! Helpers for integration tests that drive the binaries as child processes.

use std::process::Child;
use std::thread;
use std::time::{Duration, Instant};

/// Kills and reaps the child when dropped, so a failing test leaves no process behind.
pub struct KillOnDrop(pub Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Polls `cond` until it holds; returns how long that took, or `None` after `within`.
pub fn poll_until(within: Duration, mut cond: impl FnMut() -> bool) -> Option<Duration> {
    let start = Instant::now();
    while !cond() {
        if start.elapsed() >= within {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
    Some(start.elapsed())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_until_reports_success_and_timeout() {
        let mut n = 0;
        assert!(poll_until(Duration::from_secs(1), || {
            n += 1;
            n >= 3
        })
        .is_some());
        assert!(poll_until(Duration::from_millis(50), || false).is_none());
    }
}
