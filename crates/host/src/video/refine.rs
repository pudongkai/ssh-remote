//! Sharpens the picture once the screen has stopped changing, after a slow
//! link made it small or blurred.
//!
//! A picture that was sent smaller returns to full size as a blurred keyframe,
//! which is cheap, and then gets its sharp content in bands from top to
//! bottom. Then, or if the size was never reduced, the picture is encoded again
//! until nothing is left to improve.

use std::time::{Duration, Instant};

/// The screen counts as still this long after the last large change.
pub const QUIET: Duration = Duration::from_secs(1);

pub const BANDS: u32 = 8;

/// Link time a repeated picture may take per frame.
const REPEAT_TIME: f64 = 0.3;
/// Repeating ends after this many outputs below `SMALL_SHARE` of the target.
/// openh264 improves nothing for about 20 frames after going over its bitrate.
const SMALL_OUTPUTS: u32 = 25;
const SMALL_SHARE: f64 = 0.02;
/// On a link that carries the preset, repeat this often and no more.
const FAST_REPEATS: u32 = 8;
const FAST_INTERVAL: Duration = Duration::from_millis(100);
/// Small outputs hardly load a slow link, so the encoder needs pacing too.
const SLOW_INTERVAL: Duration = Duration::from_millis(33);

/// Repeating stops this long after the last large change at the latest: a
/// fixed part plus the time for this much data, up to a maximum.
const DEADLINE_BASE: Duration = Duration::from_millis(1500);
const DEADLINE_MAX: Duration = Duration::from_secs(8);
const DEADLINE_BYTES_PER_PIXEL: f64 = 900_000.0 / (2560.0 * 1440.0);

/// What to encode next to sharpen the picture, always at full size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    /// A keyframe of the picture blurred as `level` of `scaled_size` does.
    Blurred { level: usize },
    /// The same with this many of `BANDS` bands from the top sharp.
    Bands { level: usize, sharp: u32 },
    /// The last picture of those again (see `VideoEncoder::settle_frames`).
    Settle { level: usize, sharp: u32 },
    /// The picture as it is.
    Repeat,
}

/// What the link and the stream look like now.
#[derive(Debug, Clone, Copy)]
pub struct Conditions {
    /// Level of `scaled_size` in use.
    pub level: usize,
    pub pixels: u32,
    /// Estimated bandwidth in bits per second.
    pub bandwidth: f64,
    /// The link carries the preset's frame size.
    pub at_preset: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Work {
    None,
    /// The next number of sharp bands to send, 0 being the blurred keyframe,
    /// after `settle` repetitions of the previous one.
    Bands { level: usize, next: u32, settle: u32 },
    Repeat { deadline: Instant, left: u32, small: u32 },
}

/// Tracks what is left to sharpen on one stream.
pub struct Refiner {
    /// When the screen last changed a lot.
    changed: Option<Instant>,
    /// The full-size picture may lack detail: a large change filled its frame
    /// target, or the bands were interrupted.
    squeezed: bool,
    work: Work,
    last: Option<Instant>,
}

impl Refiner {
    pub fn new() -> Self {
        Refiner { changed: None, squeezed: false, work: Work::None, last: None }
    }

    /// A large change interrupts the work; what it left undone stays due.
    pub fn on_large_change(&mut self, now: Instant) {
        self.changed = Some(now);
        self.cancel();
    }

    /// The output for a large change or a keyframe used much of its target.
    pub fn on_squeezed(&mut self, keyframe: bool, now: Instant) {
        self.squeezed = true;
        // A requested keyframe comes without a change of the screen.
        if keyframe || self.changed.is_none() {
            self.changed = Some(now);
        }
    }

    /// Ends the current work. The next picture is encoded whole, so whatever
    /// was still blurred only needs repeating.
    pub fn cancel(&mut self) {
        self.squeezed |= self.work != Work::None;
        self.work = Work::None;
    }

    /// Time until there may be something to do; None if nothing is due.
    pub fn wait(&self, level: usize, now: Instant) -> Option<Duration> {
        let until = |t: Instant, spacing: Duration| (t + spacing).saturating_duration_since(now);
        match self.work {
            Work::None if level > 0 || self.squeezed => Some(self.changed.map_or(Duration::ZERO, |t| until(t, QUIET))),
            Work::None => None,
            Work::Repeat { left, .. } => {
                let interval = if left <= FAST_REPEATS { FAST_INTERVAL } else { SLOW_INTERVAL };
                Some(self.last.map_or(Duration::ZERO, |t| until(t, interval)))
            }
            _ => Some(Duration::ZERO),
        }
    }

    /// The task to do now, started if necessary.
    pub fn task(&mut self, conditions: Conditions, now: Instant) -> Option<Task> {
        if self.wait(conditions.level, now).is_none_or(|wait| !wait.is_zero()) {
            return None;
        }
        if self.work == Work::None {
            self.start(conditions, now);
        }
        match self.work {
            Work::None => None,
            Work::Bands { level, next: 0, .. } => Some(Task::Blurred { level }),
            Work::Bands { level, next, settle: 1.. } => Some(Task::Settle { level, sharp: next - 1 }),
            Work::Bands { level, next, .. } => Some(Task::Bands { level, sharp: next }),
            Work::Repeat { deadline, .. } if now >= deadline => {
                self.finish();
                None
            }
            Work::Repeat { .. } => Some(Task::Repeat),
        }
    }

    fn start(&mut self, conditions: Conditions, now: Instant) {
        self.last = None;
        if conditions.level > 0 {
            self.work = Work::Bands { level: conditions.level, next: 0, settle: 0 };
            return;
        }
        let bytes = f64::from(conditions.pixels) * DEADLINE_BYTES_PER_PIXEL;
        let transfer = Duration::from_secs_f64((bytes * 8.0 / conditions.bandwidth.max(1.0)).min(DEADLINE_MAX.as_secs_f64()));
        let (limit, left) = if conditions.at_preset { (DEADLINE_MAX, FAST_REPEATS) } else { (DEADLINE_BASE + transfer, u32::MAX) };
        let deadline = self.changed.unwrap_or(now) + limit.min(DEADLINE_MAX);
        self.work = Work::Repeat { deadline, left, small: 0 };
    }

    /// Records the output of a task. A skipped band is sent again. `settle` is
    /// what the encoder needs after each band.
    pub fn on_output(&mut self, bytes: Option<usize>, target: u32, settle: u32, now: Instant) {
        self.last = Some(now);
        match &mut self.work {
            Work::None => {}
            Work::Bands { next, settle: left, .. } => {
                if *left > 0 {
                    *left -= 1;
                } else if bytes.is_some() {
                    *next += 1;
                    *left = settle;
                }
                if *next > BANDS && *left == 0 {
                    self.finish();
                    // The bands were limited in size too.
                    self.squeezed = true;
                }
            }
            Work::Repeat { left, small, .. } => {
                let is_small = bytes.unwrap_or(0) as f64 <= f64::from(target) * SMALL_SHARE;
                *small = if is_small { *small + 1 } else { 0 };
                *left -= 1;
                if *small >= SMALL_OUTPUTS || *left == 0 {
                    self.finish();
                }
            }
        }
    }

    /// Starts the bands over, for a client that lost the picture.
    pub fn restart(&mut self) {
        if let Work::Bands { next, settle, .. } = &mut self.work {
            (*next, *settle) = (0, 0);
        }
    }

    /// Blurred pictures cannot be made; encode the picture as it is instead.
    pub fn give_up_bands(&mut self) {
        self.work = Work::None;
        self.squeezed = true;
    }

    fn finish(&mut self) {
        self.work = Work::None;
        self.squeezed = false;
    }
}

/// Frame size for repeated pictures, in bytes.
pub fn repeat_target(bandwidth: f64, preset: u32) -> u32 {
    preset.min((bandwidth / 8.0 * REPEAT_TIME) as u32)
}

/// Height of the sharp part, on macroblock borders unless it is everything.
pub fn sharp_rows(height: u32, sharp: u32) -> u32 {
    if sharp >= BANDS { height } else { (height * sharp / BANDS).next_multiple_of(16).min(height) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOW: Conditions = Conditions { level: 0, pixels: 2560 * 1440, bandwidth: 1e6, at_preset: false };

    #[test]
    fn nothing_to_do_without_need_or_before_the_screen_is_quiet() {
        let now = Instant::now();
        let mut refiner = Refiner::new();
        refiner.on_large_change(now);
        assert_eq!((refiner.wait(0, now), refiner.task(SLOW, now + QUIET)), (None, None));
        refiner.on_squeezed(false, now);
        assert_eq!(refiner.wait(0, now), Some(QUIET));
        assert_eq!(refiner.task(SLOW, now + QUIET / 2), None);
        assert_eq!(refiner.task(SLOW, now + QUIET), Some(Task::Repeat));
    }

    #[test]
    fn skipped_bands_repeat_and_all_of_them_are_sent() {
        let now = Instant::now();
        let mut refiner = Refiner::new();
        refiner.on_large_change(now);
        let later = now + QUIET;
        assert_eq!(refiner.task(Conditions { level: 1, ..SLOW }, later), Some(Task::Blurred { level: 1 }));
        refiner.on_output(Some(9), 9, 0, later);
        assert_eq!(refiner.task(SLOW, later), Some(Task::Bands { level: 1, sharp: 1 }));
        refiner.on_output(None, 9, 0, later);
        for sharp in 1..=BANDS {
            assert_eq!(refiner.task(SLOW, later), Some(Task::Bands { level: 1, sharp }));
            refiner.on_output(Some(9), 9, 0, later);
        }
        assert_eq!(refiner.task(SLOW, later), Some(Task::Repeat));
    }

    /// The change is encoded whole, so blurring the picture again would only
    /// make it worse.
    #[test]
    fn interrupted_bands_continue_as_repetitions() {
        let now = Instant::now();
        let mut refiner = Refiner::new();
        refiner.task(Conditions { level: 2, ..SLOW }, now);
        refiner.on_output(Some(9), 9, 0, now);
        refiner.on_large_change(now);
        assert_eq!(refiner.task(SLOW, now), None);
        assert_eq!(refiner.task(SLOW, now + QUIET), Some(Task::Repeat));
    }

    #[test]
    fn encoder_settles_after_each_band() {
        let now = Instant::now();
        let mut refiner = Refiner::new();
        let scaled = Conditions { level: 2, ..SLOW };
        let tasks: Vec<_> = (0..4)
            .map(|_| {
                let task = refiner.task(scaled, now).unwrap();
                refiner.on_output(Some(9), 9, 1, now);
                task
            })
            .collect();
        let level = 2;
        let expected =
            [Task::Blurred { level }, Task::Settle { level, sharp: 0 }, Task::Bands { level, sharp: 1 }, Task::Settle { level, sharp: 1 }];
        assert_eq!(tasks, expected);
        refiner.restart();
        assert_eq!(refiner.task(scaled, now), Some(Task::Blurred { level }));
    }

    #[test]
    fn repeating_ends_with_small_outputs_or_at_the_deadline() {
        let now = Instant::now();
        let start = || {
            let mut refiner = Refiner::new();
            refiner.on_large_change(now);
            refiner.on_squeezed(false, now);
            refiner
        };
        let mut refiner = start();
        let mut at = now + QUIET;
        for i in 0..12 + SMALL_OUTPUTS {
            assert_eq!(refiner.task(SLOW, at), Some(Task::Repeat));
            refiner.on_output(Some(if i < 12 { 30_000 } else { 100 }), 37_000, 0, at);
            assert_eq!(refiner.task(SLOW, at), None);
            at += SLOW_INTERVAL;
        }
        assert_eq!(refiner.task(SLOW, at), None);

        let mut refiner = start();
        refiner.task(SLOW, now + QUIET);
        refiner.on_output(Some(30_000), 37_000, 0, now);
        assert_eq!(refiner.task(SLOW, now + Duration::from_millis(7_900)), Some(Task::Repeat));
        assert_eq!(refiner.task(SLOW, now + DEADLINE_MAX), None);
        assert_eq!(refiner.wait(0, now + DEADLINE_MAX), None);
    }

    #[test]
    fn fast_links_repeat_a_few_times_with_pauses() {
        let now = Instant::now();
        let mut refiner = Refiner::new();
        refiner.on_squeezed(false, now);
        let fast = Conditions { bandwidth: 1e9, at_preset: true, ..SLOW };
        let mut at = now + QUIET;
        for _ in 0..FAST_REPEATS {
            assert_eq!(refiner.task(fast, at), Some(Task::Repeat));
            refiner.on_output(Some(60_000), 69_000, 0, at);
            assert_eq!(refiner.task(fast, at), None);
            at += FAST_INTERVAL;
        }
        assert_eq!(refiner.wait(0, at), None);
    }

    #[test]
    fn bands_cover_the_whole_height() {
        for height in [1440, 768, 1082, 16, 2] {
            let rows: Vec<u32> = (0..=BANDS).map(|n| sharp_rows(height, n)).collect();
            assert!(rows.is_sorted() && rows[0] == 0 && rows[BANDS as usize] == height, "{rows:?}");
            assert!(rows.iter().all(|r| r.is_multiple_of(2)));
        }
    }
}
