//! Fixed-rate frame timing: processing time and late wake-ups do not add up
//! over successive frames.

use std::time::{Duration, Instant};

/// When the next frame is due, after one that was due at `due` and started at
/// `started`. A start more than one interval late (a quiet screen, or falling
/// behind) begins a new rhythm instead of catching up with a burst.
pub fn next_due(due: Instant, started: Instant, interval: Duration) -> Instant {
    if started.saturating_duration_since(due) <= interval {
        due + interval
    } else {
        started + interval
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: Duration = Duration::from_millis(33);

    #[test]
    fn small_delays_do_not_add_up() {
        let start = Instant::now();
        let mut due = start;
        for _ in 0..30 {
            due = next_due(due, due + Duration::from_millis(10), INTERVAL);
        }
        assert_eq!(due, start + INTERVAL * 30);
    }

    #[test]
    fn a_long_delay_starts_a_new_rhythm() {
        let due = Instant::now();
        let started = due + INTERVAL * 5;
        let next = next_due(due, started, INTERVAL);
        assert_eq!(next, started + INTERVAL);
        assert_eq!(next_due(next, next, INTERVAL), next + INTERVAL);
    }
}
