//! Output resolution shared by every capture source, and when a slow link gets
//! smaller pictures.

use std::time::{Duration, Instant};

/// Largest frame H.264 allows (level 5.2), in 16x16 macroblocks. The hardware
/// encoder fails on bigger frames and the client's decoder rejects them.
pub const MAX_MACROBLOCKS: u32 = 36_864;

/// Output size in pixels: native pixel size (`points * scale`) capped at
/// `max_width` and at `MAX_MACROBLOCKS`, aspect ratio kept, height rounded to
/// nearest, both dimensions even (encoders need 4:2:0 chroma) and at least 2.
/// A non-finite or non-positive `scale` counts as 1.
pub fn output_size(width_pt: u32, height_pt: u32, scale: f32, max_width: u32) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { f64::from(scale) } else { 1.0 };
    let native_w = (f64::from(width_pt) * scale).round().max(2.0);
    let native_h = (f64::from(height_pt) * scale).round().max(2.0);
    let size_at = |w: f64| {
        let even = |v: f64| ((v as u32) & !1).max(2);
        (even(w), even((native_h * w / native_w).round()))
    };
    let mut w = native_w.min(f64::from(max_width.max(2)));
    let (ew, eh) = size_at(w);
    let blocks = macroblocks(ew, eh);
    if blocks > MAX_MACROBLOCKS {
        // Scale both sides by the area ratio, then step down past rounding.
        w = (w * (f64::from(MAX_MACROBLOCKS) / f64::from(blocks)).sqrt()).floor();
        while w > 2.0 && macroblocks(size_at(w).0, size_at(w).1) > MAX_MACROBLOCKS {
            w -= 2.0;
        }
    }
    size_at(w)
}

fn macroblocks(width: u32, height: u32) -> u32 {
    width.div_ceil(16) * height.div_ceil(16)
}

/// Output scales to choose from, by level.
const SCALES: [f64; 3] = [1.0, 0.75, 0.5];

/// A level is used if it leaves frames at least this many bits per pixel.
const MIN_BITS_PER_PIXEL: f64 = 0.09;
/// A size in use is kept down to this, so that a varying estimate does not
/// change it.
const KEEP_BITS_PER_PIXEL: f64 = 0.07;
/// What the next larger size needs before it is used again, and for how long.
const RAISE_BITS_PER_PIXEL: f64 = 0.11;
const RAISE_AFTER: Duration = Duration::from_secs(2);
/// A larger size that the link did not carry for this long was a mistake. Each
/// one costs a big keyframe, so the next attempt waits twice as long.
const RAISE_PROVEN: Duration = Duration::from_secs(10);
const MAX_RAISE_AFTER: Duration = Duration::from_secs(32);
/// The link may have changed by then, so the wait is short again.
const FORGET_MISTAKE: Duration = Duration::from_secs(60);

/// Frames above this multiple of their target are more than the encoder can
/// squeeze at this size.
const OVERSIZED: f64 = 1.4;

/// How long a continuing change goes straight back to the smaller size.
const REMEMBER: Duration = Duration::from_secs(30);

/// `full` at a level: even, no side below half.
pub fn scaled_size(full: (u32, u32), level: usize) -> (u32, u32) {
    let scaled = |side: u32| {
        let nearest = (f64::from(side) * SCALES[level] / 2.0).round() as u32 * 2;
        nearest.max(side.div_ceil(2).next_multiple_of(2)).min(side)
    };
    (scaled(full.0), scaled(full.1))
}

/// What the choice of a level depends on.
#[derive(Debug, Clone, Copy)]
pub struct Demand {
    pub full: (u32, u32),
    /// Frame size the link allows, in bytes, and the preset's upper bound.
    pub target: u32,
    pub preset: u32,
    /// Large changes follow each other faster than the link takes them.
    pub continuous: bool,
    /// Size of the last large change relative to its target.
    pub last_ratio: f64,
}

/// Picks the output size of large changes. Kept for a whole connection.
#[derive(Debug)]
pub struct SizeChooser {
    level: usize,
    last_scaled: Option<Instant>,
    /// Since when a larger size seems possible, and how long that has to last.
    raise_since: Option<Instant>,
    raise_after: Duration,
    last_raised: Option<Instant>,
    last_mistake: Option<Instant>,
    disabled: bool,
}

impl Default for SizeChooser {
    fn default() -> Self {
        SizeChooser { level: 0, last_scaled: None, raise_since: None, raise_after: RAISE_AFTER, last_raised: None, last_mistake: None, disabled: false }
    }
}

impl SizeChooser {
    pub fn level(&self) -> usize {
        self.level
    }

    /// Returns to the full size.
    pub fn reset(&mut self) {
        self.level = 0;
        self.raise_since = None;
    }

    /// Scaling does not work here; always use the full size from now on.
    pub fn disable(&mut self) {
        self.disabled = true;
        self.reset();
    }

    /// Level for a large change encoded at `now`.
    pub fn choose(&mut self, demand: Demand, now: Instant) -> usize {
        if self.disabled {
            return 0;
        }
        let smallest = SCALES.len() - 1;
        let bits_per_pixel = |level: usize| {
            let (w, h) = scaled_size(demand.full, level);
            f64::from(demand.target) * 8.0 / (f64::from(w) * f64::from(h))
        };
        let at_preset = demand.target >= demand.preset;
        let enough = |level: usize| at_preset || bits_per_pixel(level) >= MIN_BITS_PER_PIXEL;
        let best = (0..smallest).find(|&level| enough(level)).unwrap_or(smallest);
        let keep = self.level > 0 && bits_per_pixel(self.level) >= KEEP_BITS_PER_PIXEL;
        let scaled_recently = self.last_scaled.is_some_and(|t| now.saturating_duration_since(t) < REMEMBER);
        let too_big = demand.last_ratio > OVERSIZED || (self.level == 0 && scaled_recently);
        if best > self.level && !keep && demand.continuous && too_big {
            self.lower_to(best, now);
        } else if self.level > 0 && (at_preset || bits_per_pixel(self.level - 1) >= RAISE_BITS_PER_PIXEL) {
            if self.last_mistake.is_some_and(|t| now.saturating_duration_since(t) >= FORGET_MISTAKE) {
                (self.raise_after, self.last_mistake) = (RAISE_AFTER, None);
            }
            let since = *self.raise_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= self.raise_after {
                self.level = if at_preset { 0 } else { self.level - 1 };
                self.raise_since = None;
                self.last_raised = Some(now);
            }
        } else {
            self.raise_since = None;
        }
        if self.level > 0 {
            self.last_scaled = Some(now);
        }
        self.level
    }

    fn lower_to(&mut self, level: usize, now: Instant) {
        self.level = level;
        self.raise_since = None;
        if let Some(raised) = self.last_raised.take() {
            let failed = now.saturating_duration_since(raised) < RAISE_PROVEN;
            if failed {
                self.raise_after = (self.raise_after * 2).min(MAX_RAISE_AFTER);
                self.last_mistake = Some(now);
                tracing::debug!(wait = ?self.raise_after, "the link did not carry the larger pictures");
            } else {
                self.raise_after = RAISE_AFTER;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_sizes_keep_the_shape_and_stay_above_half() {
        for full in [(2560, 1440), (1920, 1080), (1080, 1920), (1920, 1200), (1366, 768), (1998, 1124), (1078, 1918), (3456, 2234), (2, 2)] {
            assert_eq!(scaled_size(full, 0), full);
            for level in 1..SCALES.len() {
                let (w, h) = scaled_size(full, level);
                assert!(w.is_multiple_of(2) && h.is_multiple_of(2), "{w}x{h}");
                assert!(w * 2 >= full.0 && h * 2 >= full.1 && w <= full.0 && h <= full.1, "{w}x{h}");
                if full.0 > 100 {
                    let stretch = (f64::from(w) / f64::from(h)) / (f64::from(full.0) / f64::from(full.1));
                    assert!((stretch - 1.0).abs() < 0.005, "{full:?} -> {w}x{h}");
                }
            }
        }
        assert_eq!(scaled_size((2560, 1440), 1), (1920, 1080));
        assert_eq!(scaled_size((2560, 1440), 2), (1280, 720));
    }

    /// Whatever the link, no side gets below half.
    #[test]
    fn slowest_link_gets_half_the_size_at_least() {
        for (full, smallest) in [
            ((2560, 1440), (1280, 720)),
            ((1920, 1080), (960, 540)),
            ((1366, 768), (684, 384)),
            ((1080, 1920), (540, 960)),
            ((2, 2), (2, 2)),
        ] {
            let (mut chooser, now) = (SizeChooser::default(), Instant::now());
            for second in 0..10 {
                let demand = Demand { full, ..demand(1) };
                chooser.choose(demand, now + Duration::from_secs(second));
            }
            assert_eq!(scaled_size(full, chooser.level()), smallest);
        }
    }

    fn demand(target: u32) -> Demand {
        Demand { full: (2560, 1440), target, preset: 69_120, continuous: true, last_ratio: 2.0 }
    }

    #[test]
    fn shrinks_only_for_continuous_changes_the_encoder_cannot_squeeze() {
        let now = Instant::now();
        let level = |demand| SizeChooser::default().choose(demand, now);
        assert_eq!((level(demand(10_000)), level(demand(30_000)), level(demand(60_000))), (2, 1, 0));
        assert_eq!(level(Demand { continuous: false, ..demand(10_000) }), 0);
        assert_eq!(level(Demand { last_ratio: 1.2, ..demand(10_000) }), 0);
        assert_eq!(level(demand(69_120)), 0);
    }

    #[test]
    fn remembers_the_smaller_size_for_a_while() {
        let start = Instant::now();
        let mut chooser = SizeChooser::default();
        chooser.choose(demand(10_000), start);
        chooser.reset();
        let squeezed = Demand { last_ratio: 0.5, ..demand(10_000) };
        assert_eq!(chooser.choose(Demand { continuous: false, ..squeezed }, start + Duration::from_secs(20)), 0);
        assert_eq!(chooser.choose(squeezed, start + Duration::from_secs(20)), 2);
        chooser.reset();
        assert_eq!(chooser.choose(squeezed, start + Duration::from_secs(51)), 0);
    }

    #[test]
    fn grows_back_step_by_step_or_at_once_at_the_preset() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut chooser = SizeChooser::default();
        assert_eq!(chooser.choose(demand(10_000), at(0)), 2);
        let calm = |target| Demand { last_ratio: 1.0, ..demand(target) };
        assert_eq!(chooser.choose(calm(30_000), at(100)), 2);
        assert_eq!(chooser.choose(calm(10_000), at(600)), 2, "the time starts over");
        assert_eq!(chooser.choose(calm(30_000), at(1000)), 2);
        assert_eq!(chooser.choose(calm(30_000), at(3000)), 1);
        assert_eq!(chooser.choose(calm(30_000), at(9000)), 1);
        chooser.choose(demand(10_000), at(20_000));
        assert_eq!(chooser.choose(calm(69_120), at(21_000)), 2, "one high estimate proves nothing");
        assert_eq!(chooser.choose(calm(69_120), at(23_000)), 0);
        chooser.disable();
        assert_eq!(chooser.choose(demand(10_000), at(23_100)), 0);
    }

    #[test]
    fn a_varying_estimate_does_not_change_the_size() {
        let start = Instant::now();
        let mut chooser = SizeChooser::default();
        for i in 0..100 {
            let target = [30_000, 20_000, 26_000, 45_000][i % 4];
            assert_eq!(chooser.choose(demand(target), start + Duration::from_millis(i as u64 * 100)), 1);
        }
        assert_eq!(chooser.choose(demand(15_000), start + Duration::from_secs(10)), 2);
    }

    /// How long a target stays high until the size goes up.
    fn time_to_raise(chooser: &mut SizeChooser, now: &mut Instant) -> u64 {
        let start = *now;
        while chooser.choose(demand(55_000), *now) > 0 {
            *now += Duration::from_millis(100);
        }
        now.saturating_duration_since(start).as_secs()
    }

    #[test]
    fn each_raise_the_link_does_not_carry_doubles_the_wait() {
        let mut now = Instant::now();
        let mut chooser = SizeChooser::default();
        for expected in [2, 4, 8, 16, 32, 32] {
            assert_eq!(chooser.choose(demand(30_000), now), 1);
            assert_eq!(time_to_raise(&mut chooser, &mut now), expected);
            now += Duration::from_secs(5);
        }
        now += RAISE_PROVEN;
        assert_eq!(chooser.choose(demand(30_000), now), 1);
        assert_eq!(time_to_raise(&mut chooser, &mut now), 2, "the last raise was right");
        assert_eq!(chooser.choose(demand(30_000), now), 1);
        now += FORGET_MISTAKE;
        assert_eq!(time_to_raise(&mut chooser, &mut now), 2, "the mistake is forgotten");
    }

    #[test]
    fn scales_caps_and_keeps_even() {
        // Retina 1440x900 pt -> 2880x1800 px, capped at 1920.
        assert_eq!(output_size(1440, 900, 2.0, 1920), (1920, 1200));
        // Smaller than the cap: native pixels.
        assert_eq!(output_size(1280, 720, 1.0, 1920), (1280, 720));
        // Odd width is made even; height is rounded to nearest, then made even.
        assert_eq!(output_size(1366, 768, 1.0, 1001), (1000, 562));
        assert_eq!(output_size(1280, 720, 1.0, 641), (640, 360));
        assert_eq!(output_size(1000, 333, 1.0, 1000), (1000, 332));
        assert_eq!(output_size(1000, 335, 1.0, 999), (998, 334));
    }

    #[test]
    fn stays_within_h264_frame_limit() {
        // 16:10 5K (2560x1600 pt @2x) capped at 4096 wide would be 4096x2560.
        let (w, h) = output_size(2560, 1600, 2.0, 4096);
        assert!(macroblocks(w, h) <= MAX_MACROBLOCKS, "{w}x{h}");
        assert!(w > 3800 && (f64::from(w) / f64::from(h) - 1.6).abs() < 0.01, "{w}x{h}");
        // Sizes already within the limit are untouched.
        assert_eq!(output_size(2560, 1440, 2.0, 4096), (4096, 2304));
        assert_eq!(output_size(1728, 1117, 2.0, 4096), (3456, 2234));
        assert_eq!(output_size(1920, 1080, 2.0, 4096), (3840, 2160));
    }

    #[test]
    fn degenerate_inputs_stay_at_least_two() {
        assert_eq!(output_size(1440, 900, f32::NAN, 0), (2, 2));
        assert_eq!(output_size(0, 0, 1.0, 1920), (2, 2));
        assert_eq!(output_size(1280, 720, -1.0, 1920), (1280, 720));
    }
}
