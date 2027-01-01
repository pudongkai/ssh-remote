//! Wall-clock timestamps used in `Ping`/`Pong` and `VideoFrame::capture_ts_us`.

use std::time::{SystemTime, UNIX_EPOCH};

/// Current Unix time in microseconds (0 if the clock is before the epoch).
pub fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
}

/// Current Unix time in milliseconds.
pub fn now_ms() -> u64 {
    now_us() / 1000
}

/// Microseconds elapsed since `ts_us` (saturates at 0 if `ts_us` is in the future).
pub fn elapsed_us(ts_us: u64) -> u64 {
    now_us().saturating_sub(ts_us)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_enough_and_consistent() {
        let a = now_us();
        let b = now_us();
        assert!(b >= a);
        assert!(a > 1_600_000_000_000_000);
        assert_eq!(elapsed_us(u64::MAX), 0);
        assert!(now_ms() >= a / 1000);
    }
}
