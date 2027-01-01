//! Flow control of one connection: how much video may be on its way to the
//! client, measured from the client's `VideoAck`s, and the frame size that
//! keeps a slow link responsive. Every method takes the current time, so tests
//! can run it against a simulated link.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{bitrate_for_frame_bytes, frame_bytes_for_bitrate};
use super::size::SizeChooser;

/// How long the client has to announce `VideoAck` support.
const NEGOTIATION_TIME: Duration = Duration::from_secs(1);

/// Video allowed to queue in front of the link, on top of what is in transit.
const QUEUE_TIME: Duration = Duration::from_millis(70);

/// The limit never assumes a link faster than this multiple of the preset
/// bitrate, which bounds the backlog when a fast link suddenly slows down.
const MAX_OVER_PRESET: f64 = 1.25;

/// Share of the estimated bandwidth given to video.
const BANDWIDTH_SHARE: f64 = 0.9;

/// Link time one frame should take.
const FRAME_TIME: Duration = Duration::from_millis(90);

/// Floors that keep video moving after a wrong estimate.
const MIN_BITRATE: f64 = 150_000.0;
const MIN_FRAME_BYTES: u32 = 2_000;
/// The target stops falling here, so a lower estimate, which a few frames of
/// some bytes easily cause, would only delay the recovery.
const MIN_BANDWIDTH: f64 = MIN_BITRATE / BANDWIDTH_SHARE;

/// Bandwidth is averaged over this many samples.
const BANDWIDTH_SAMPLES: usize = 4;
const MIN_TRANSFER: Duration = Duration::from_millis(1);

/// Small frames only count when they queued for this long, and took some time
/// themselves. Otherwise jitter, or several of them arriving together after a
/// stall, would be mistaken for a slow link.
const QUEUE_MARGIN: Duration = Duration::from_millis(150);
const SMALL_TRANSFER: Duration = Duration::from_millis(10);

/// Upward steps of the estimate.
const RAISE_FACTOR: f64 = 1.25;
const RAISE_INTERVAL: Duration = Duration::from_millis(200);
/// Steps come this slowly if the samples do not prove more bandwidth because
/// the screen changes too rarely to fill the link.
const PROBE_INTERVAL: Duration = Duration::from_millis(500);

/// Video that waits for acknowledgements leaves gaps on the link that look like
/// saved up credit, which hides a link that got faster. So this often, if the
/// link may be faster, more data is allowed in flight to close the gaps. That
/// lasts until this many samples in a row did not raise the estimate.
const FILL_INTERVAL: Duration = Duration::from_secs(4);
const FILL_SAMPLES: u32 = 5;
const FILL_FACTOR: f64 = 1.5;

/// A link that was idle for a moment may carry the next bytes faster than its
/// bandwidth, as much as it could have sent in this time. Without allowing for
/// that, video with short pauses looks like a link several times as fast.
const BURST_CREDIT: Duration = Duration::from_millis(100);

/// Burst credit and jitter are assumed to speed up a frame by less than this, so
/// one that is fast even with this added to its time proves at least that
/// bandwidth. With more credit the estimate is too high until the next samples. Only
/// frames far above their target get there, for which an encoder then skips so
/// many others that raising the estimate in steps would take too long.
const MAX_HEAD_START: Duration = Duration::from_millis(500);

/// After this long without video a link may have saved up burst credit, and TCP
/// has to speed up again, so the next frame measures it badly.
const IDLE_TIME: Duration = Duration::from_secs(1);
/// An after-idle frame taking at least this long still proves a slow link.
const IDLE_SLOW_TRANSFER: Duration = Duration::from_millis(500);

const PING_INTERVAL: Duration = Duration::from_millis(500);
/// Continuous video pauses for a round-trip measurement this often.
const MAX_PING_AGE: Duration = Duration::from_secs(5);
const RTT_WINDOW: Duration = Duration::from_secs(10);
/// Round trips this much above the minimum suggest the path got longer.
const RTT_RISE: Duration = Duration::from_millis(20);
/// Consecutive raised round trips needed to accept a longer path.
const RTT_RISE_SAMPLES: usize = 3;

/// Before the first estimate, a small frame that took less than this is not
/// measured: most of the time may be jitter.
const FIRST_TRANSFER: Duration = Duration::from_millis(100);

/// A bitrate change below this share of the last logged value is not logged.
const LOG_CHANGE: f64 = 0.25;
const LOG_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Waiting for the client to announce support.
    Negotiating,
    /// The client acknowledges frames; flow control is on.
    Active,
    /// The client does not acknowledge frames; video is sent at the preset.
    Legacy,
}

/// Upper bound set by the quality preset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ceiling {
    pub bitrate: u32,
    pub fps: u32,
}

impl Ceiling {
    fn frame_bytes(self) -> u32 {
        frame_bytes_for_bitrate(self.bitrate, self.fps) as u32
    }
}

struct Sent {
    seq: u64,
    bytes: usize,
    at: Instant,
    keyframe: bool,
    /// Sent on a link without video for `IDLE_TIME`.
    after_idle: bool,
}

/// State of the link, shared by the session and encoder threads. It outlives
/// encoder restarts, so a changed quality keeps what is known about the link.
#[derive(Clone)]
pub struct LinkControl(Arc<Mutex<Link>>);

impl LinkControl {
    /// Call once `HelloAck` is queued.
    pub fn new(now: Instant) -> Self {
        LinkControl(Arc::new(Mutex::new(Link::new(now))))
    }

    pub fn lock(&self) -> MutexGuard<'_, Link> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Link {
    mode: Mode,
    started: Instant,
    ceiling: Option<Ceiling>,
    next_seq: u64,
    in_flight: VecDeque<Sent>,
    last_ack: Option<Instant>,
    /// Time without video on the link since the last measurement.
    idle: Duration,
    /// A picture had to wait for the link since the last measurement.
    held_back: bool,
    bad_ack_logged: bool,
    bandwidth: Bandwidth,
    round_trip: RoundTrip,
    /// Output size in use, kept along with the estimates it follows from.
    pub size: SizeChooser,
    logged: Option<(Instant, u32, (u32, u32))>,
}

impl Link {
    fn new(now: Instant) -> Self {
        Link {
            mode: Mode::Negotiating,
            started: now,
            ceiling: None,
            next_seq: 0,
            in_flight: VecDeque::new(),
            last_ack: None,
            idle: Duration::ZERO,
            held_back: false,
            bad_ack_logged: false,
            bandwidth: Bandwidth::default(),
            round_trip: RoundTrip::default(),
            size: SizeChooser::default(),
            logged: None,
        }
    }

    /// The current mode; negotiation ends by itself after `NEGOTIATION_TIME`.
    pub fn mode(&mut self, now: Instant) -> Mode {
        if self.mode == Mode::Negotiating && now.saturating_duration_since(self.started) >= NEGOTIATION_TIME {
            self.use_legacy("no VideoAck from the client in time");
        }
        self.mode
    }

    /// A message other than `VideoAck` arrived. A client that supports it sends
    /// `VideoAck` first.
    pub fn on_other_message(&mut self) {
        if self.mode == Mode::Negotiating {
            self.use_legacy("the client did not announce VideoAck");
        }
    }

    fn use_legacy(&mut self, reason: &str) {
        tracing::info!(reason, "video flow control off");
        self.mode = Mode::Legacy;
        self.in_flight.clear();
    }

    pub fn set_ceiling(&mut self, ceiling: Ceiling) {
        self.ceiling = Some(ceiling);
    }

    /// Records a frame handed to the send queue and returns its number.
    pub fn on_sent(&mut self, bytes: usize, keyframe: bool, now: Instant) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.mode != Mode::Legacy {
            let idle = self.last_ack.is_none_or(|t| now.saturating_duration_since(t) > IDLE_TIME);
            let after_idle = self.in_flight.is_empty() && idle;
            self.in_flight.push_back(Sent { seq, bytes, at: now, keyframe, after_idle });
        }
        seq
    }

    /// Handles `VideoAck`: every frame below `next_seq` has arrived.
    pub fn on_ack(&mut self, next_seq: u64, now: Instant) {
        if self.mode != Mode::Active {
            tracing::info!("video flow control on");
            if self.mode == Mode::Negotiating {
                // The client answers `HelloAck` at once, so this is a first
                // round trip for frames sent before any ping.
                self.round_trip.window.push_back((now, now.saturating_duration_since(self.started)));
            }
            self.mode = Mode::Active;
        }
        if next_seq > self.next_seq {
            if !std::mem::replace(&mut self.bad_ack_logged, true) {
                tracing::warn!(next_seq, sent = self.next_seq, "client acknowledged video that was never sent");
            }
            return;
        }
        let count = self.in_flight.iter().take_while(|f| f.seq < next_seq).count();
        let acked: Vec<Sent> = self.in_flight.drain(..count).collect();
        let Some(first) = acked.first() else { return };
        self.measure(first, acked.iter().map(|f| f.bytes).sum(), now);
        self.last_ack = Some(now);
    }

    /// Takes one bandwidth sample from frames acknowledged together.
    fn measure(&mut self, first: &Sent, bytes: usize, now: Instant) {
        let arrival = first.at + self.round_trip.min().unwrap_or_default();
        let start = self.last_ack.map_or(arrival, |t| t.max(arrival));
        let transfer = now.saturating_duration_since(start).max(MIN_TRANSFER);
        let small = bytes < self.frame_target() as usize / 2;
        self.idle += self.last_ack.map_or(BURST_CREDIT, |t| arrival.saturating_duration_since(t));
        tracing::trace!(bytes, ?transfer, idle = ?self.idle, estimate = self.bandwidth.estimate, "video acknowledged");
        if self.bandwidth.estimate.is_none() {
            // Arriving too early means that the round trip is not known yet.
            let unknown = self.round_trip.min().is_none() || now <= start;
            if unknown || (small && transfer < FIRST_TRANSFER) {
                return;
            }
        } else {
            let queued = self.last_ack.is_some_and(|t| t > arrival + QUEUE_MARGIN);
            if small && (!queued || transfer < SMALL_TRANSFER) {
                return;
            }
            self.bandwidth.raise_to_proven(bytes, transfer);
            if first.after_idle && (transfer < IDLE_SLOW_TRANSFER || self.bandwidth.is_raised_by(bytes, transfer)) {
                return;
            }
        }
        let idle = std::mem::take(&mut self.idle).min(BURST_CREDIT);
        let filled = std::mem::take(&mut self.held_back) || self.bandwidth.fill_samples > 0;
        self.bandwidth.add(Sample { bytes, transfer, idle, credit: self.bandwidth.credit, filled }, now);
    }

    /// Whether another frame may be encoded now.
    pub fn permits(&mut self, keyframe: bool, now: Instant) -> bool {
        if self.mode(now) == Mode::Legacy || self.in_flight.is_empty() {
            return true;
        }
        let permitted = !keyframe
            && !self.round_trip.wants_empty_link(now)
            && self.limit().is_some_and(|limit| self.in_flight_bytes() <= limit);
        self.held_back |= !permitted;
        permitted
    }

    pub fn is_idle(&self) -> bool {
        self.in_flight.is_empty()
    }

    fn in_flight_bytes(&self) -> usize {
        self.in_flight.iter().map(|f| f.bytes).sum()
    }

    /// Bytes that may be in flight before the next frame is added.
    fn limit(&self) -> Option<usize> {
        let preset = self.ceiling.map_or(f64::INFINITY, |p| f64::from(p.bitrate) * MAX_OVER_PRESET);
        let factor = if self.bandwidth.fill_samples > 0 { FILL_FACTOR } else { 1.0 };
        let bps = (self.bandwidth.estimate? * factor).min(preset);
        let time = self.round_trip.min().unwrap_or_default() + QUEUE_TIME;
        Some((bps / 8.0 * time.as_secs_f64()) as usize)
    }

    /// A keyframe is on its way, so another one would not help the client yet.
    pub fn keyframe_in_flight(&self) -> bool {
        self.in_flight.iter().any(|f| f.keyframe)
    }

    /// Whether to send a `Ping` carrying `ts_us`. Only an idle link gives a
    /// round trip free of our own queue.
    pub fn take_ping(&mut self, ts_us: u64, now: Instant) -> bool {
        self.mode == Mode::Active && self.in_flight.is_empty() && self.round_trip.take_ping(ts_us, now)
    }

    pub fn on_pong(&mut self, ts_us: u64, now: Instant) {
        self.round_trip.on_pong(ts_us, now);
    }

    /// Estimated bandwidth in bits per second, once measured.
    pub fn bandwidth(&self) -> Option<f64> {
        self.bandwidth.estimate
    }

    /// Bitrate video may use, in bits per second.
    pub fn target_bitrate(&self) -> u32 {
        let preset = self.ceiling.map_or(u32::MAX, |p| p.bitrate);
        match self.bandwidth.estimate {
            Some(bps) if self.mode == Mode::Active => preset.min((bps * BANDWIDTH_SHARE).max(MIN_BITRATE) as u32),
            _ => preset,
        }
    }

    /// Size one encoded frame should have, in bytes.
    pub fn frame_target(&self) -> u32 {
        let preset = self.preset_frame_bytes();
        if self.mode != Mode::Active || self.bandwidth.estimate.is_none() {
            return preset;
        }
        let bytes = f64::from(self.target_bitrate()) / 8.0 * FRAME_TIME.as_secs_f64();
        preset.min((bytes as u32).max(MIN_FRAME_BYTES))
    }

    /// Encoder bitrate for frames of `bytes` bytes.
    pub fn encoder_bitrate(&self, bytes: u32) -> u32 {
        match self.ceiling {
            Some(ceiling) if bytes < ceiling.frame_bytes() => bitrate_for_frame_bytes(bytes as usize, ceiling.fps),
            Some(ceiling) => ceiling.bitrate,
            None => u32::MAX,
        }
    }

    /// Frame size at the preset's bitrate; `frame_target` never exceeds it.
    pub fn preset_frame_bytes(&self) -> u32 {
        self.ceiling.map_or(u32::MAX, Ceiling::frame_bytes)
    }

    /// Logs the target and output size when they changed noticeably.
    pub fn log_change(&mut self, size: (u32, u32), now: Instant) {
        if self.mode != Mode::Active {
            return;
        }
        let bitrate = self.target_bitrate();
        if let Some((at, old, old_size)) = self.logged {
            let change = (f64::from(bitrate) / f64::from(old.max(1)) - 1.0).abs();
            if now.saturating_duration_since(at) < LOG_INTERVAL || (change < LOG_CHANGE && size == old_size) {
                return;
            }
        }
        self.logged = Some((now, bitrate, size));
        tracing::info!(
            target_kbps = bitrate / 1000,
            width = size.0,
            height = size.1,
            bandwidth_kbps = self.bandwidth.estimate.map(|b| (b / 1000.0) as u64),
            min_rtt_ms = self.round_trip.min().map(|d| d.as_millis() as u64),
            "video target changed"
        );
    }
}

struct Sample {
    bytes: usize,
    transfer: Duration,
    /// Time the link was idle before it, and credit it may have had until then.
    idle: Duration,
    credit: Duration,
    /// Video was sent as fast as the link allowed.
    filled: bool,
}

/// Bandwidth estimate: drops at once, rises in steps or to what is proven.
#[derive(Default)]
struct Bandwidth {
    /// Bits per second.
    estimate: Option<f64>,
    samples: VecDeque<Sample>,
    /// Credit the link may have left after the last sample.
    credit: Duration,
    raised: Option<Instant>,
    lowered: Option<Instant>,
    /// Samples left to take with more data in flight, and when that last ended.
    fill_samples: u32,
    filled: Option<Instant>,
}

impl Bandwidth {
    fn is_raised_by(&self, bytes: usize, transfer: Duration) -> bool {
        self.estimate.is_some_and(|estimate| bits_per_second(bytes, transfer) > estimate)
    }

    /// Raises the estimate to what this frame proves whatever the samples
    /// before it say, which are dropped then.
    fn raise_to_proven(&mut self, bytes: usize, transfer: Duration) {
        let proven = bits_per_second(bytes, transfer + MAX_HEAD_START);
        if self.estimate.is_some_and(|estimate| proven > estimate) {
            self.estimate = Some(proven);
            self.samples.clear();
        }
    }

    /// The samples say how fast the link is at most, and, if saved up credit
    /// carried a part of them, at least. The estimate is kept between the two.
    fn add(&mut self, sample: Sample, now: Instant) {
        let Sample { bytes, transfer, idle, .. } = sample;
        self.samples.push_back(sample);
        if self.samples.len() > BANDWIDTH_SAMPLES {
            self.samples.pop_front();
        }
        let window_bytes = self.samples.iter().map(|s| s.bytes).sum();
        let busy: Duration = self.samples.iter().map(|s| s.transfer).sum();
        let idle_before: Duration = self.samples.iter().map(|s| s.idle).sum();
        let most = bits_per_second(window_bytes, busy).max(MIN_BANDWIDTH);
        let least = bits_per_second(window_bytes, busy + idle_before + self.samples[0].credit);
        self.update(least, most, now);
        // What the sample gained over the estimate came from the credit.
        let usual = Duration::from_secs_f64(bytes as f64 * 8.0 / self.estimate.unwrap_or(most));
        self.credit = (self.credit + idle).min(BURST_CREDIT).saturating_sub(usual.saturating_sub(transfer));
    }

    fn update(&mut self, least: f64, most: f64, now: Instant) {
        let Some(estimate) = self.estimate.filter(|estimate| most > *estimate) else {
            self.estimate = Some(most);
            self.lowered = Some(now);
            if self.fill_samples > 0 {
                (self.fill_samples, self.filled) = (0, Some(now));
            }
            return;
        };
        let waited = |since: Option<Instant>, time| since.is_none_or(|t| now.saturating_duration_since(t) >= time);
        let proven = least > estimate;
        let filled = self.samples.iter().any(|s| s.filled);
        let may_raise = if proven {
            waited(self.raised, RAISE_INTERVAL)
        } else {
            !filled && waited(self.raised, PROBE_INTERVAL) && waited(self.lowered, PROBE_INTERVAL)
        };
        if may_raise {
            let limit = if proven { least } else { most };
            self.estimate = Some(limit.min(estimate * RAISE_FACTOR));
            self.raised = Some(now);
        }
        if self.fill_samples > 0 {
            self.fill_samples = if may_raise { FILL_SAMPLES } else { self.fill_samples - 1 };
            self.filled = Some(now);
        } else if filled && most > estimate * RAISE_FACTOR && waited(self.filled, FILL_INTERVAL) {
            self.fill_samples = FILL_SAMPLES;
        }
    }
}

fn bits_per_second(bytes: usize, time: Duration) -> f64 {
    bytes as f64 * 8.0 / time.as_secs_f64()
}

/// Minimum round trip of the path, measured with `Ping` while no video is in flight.
#[derive(Default)]
struct RoundTrip {
    /// Recent measurements; the latest one is kept however old it gets.
    window: VecDeque<(Instant, Duration)>,
    /// Consecutive measurements above the minimum.
    raised: Vec<Duration>,
    last_ping: Option<(Instant, u64)>,
}

impl RoundTrip {
    fn min(&self) -> Option<Duration> {
        self.window.iter().map(|w| w.1).min()
    }

    fn ping_age(&self, now: Instant) -> Duration {
        self.last_ping.map_or(Duration::MAX, |(at, _)| now.saturating_duration_since(at))
    }

    /// Whether video should pause until a ping can be sent.
    fn wants_empty_link(&self, now: Instant) -> bool {
        let max_age = if self.raised.is_empty() { MAX_PING_AGE } else { PING_INTERVAL };
        self.ping_age(now) > max_age
    }

    fn take_ping(&mut self, ts_us: u64, now: Instant) -> bool {
        if self.ping_age(now) < PING_INTERVAL {
            return false;
        }
        self.last_ping = Some((now, ts_us));
        true
    }

    fn on_pong(&mut self, ts_us: u64, now: Instant) {
        let Some((sent, _)) = self.last_ping.filter(|p| p.1 == ts_us) else { return };
        let rtt = now.saturating_duration_since(sent);
        if self.min().is_some_and(|min| rtt > min + RTT_RISE) {
            self.raised.push(rtt);
            if self.raised.len() >= RTT_RISE_SAMPLES {
                self.window.clear();
                self.window.extend(self.raised.drain(..).map(|rtt| (now, rtt)));
            }
            return;
        }
        self.raised.clear();
        self.window.push_back((now, rtt));
        while self.window.len() > 1 && now.saturating_duration_since(self.window[0].0) > RTT_WINDOW {
            self.window.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);
    const HIGH: Ceiling = Ceiling { bitrate: 16_588_800, fps: 30 };

    /// An active link whose round trip is known to be `rtt_ms`.
    fn active(rtt_ms: u32) -> (Link, Instant) {
        let start = Instant::now();
        let mut link = Link::new(start);
        link.set_ceiling(HIGH);
        let now = start + MS * rtt_ms;
        link.on_ack(0, now);
        assert!(link.take_ping(1, start));
        link.on_pong(1, now);
        (link, now)
    }

    #[test]
    fn limits_bytes_in_flight_and_allows_any_frame_on_an_idle_link() {
        let (mut link, now) = active(50);
        assert!(link.permits(true, now));
        link.on_sent(400_000, true, now);
        assert!(!link.permits(false, now), "one frame until the link is measured");
        assert!(link.keyframe_in_flight());
        // 400 KB in one second of transfer.
        let now = now + MS * 1050;
        link.on_ack(1, now);
        assert!(!link.keyframe_in_flight());
        assert_eq!(link.bandwidth().map(|b| b.round()), Some(3_200_000.0));
        // 400 KB/s * (50 + 70) ms = 48 KB.
        link.on_sent(48_000, false, now);
        assert!(link.permits(false, now));
        assert!(!link.permits(true, now), "keyframes wait for an empty link");
        link.on_sent(1_000, false, now);
        assert!(!link.permits(false, now));
    }

    #[test]
    fn targets_follow_bandwidth_up_to_the_preset() {
        let (mut link, now) = active(50);
        assert_eq!(link.frame_target(), 69_120);
        link.on_sent(125_000, false, now);
        link.on_ack(1, now + MS * 1050);
        assert_eq!(link.target_bitrate(), 900_000);
        assert_eq!(link.frame_target(), 10_125);
        link.set_ceiling(Ceiling { bitrate: 500_000, fps: 30 });
        assert_eq!((link.target_bitrate(), link.frame_target()), (500_000, 2_083));
    }

    #[test]
    fn odd_acks_are_ignored() {
        let (mut link, now) = active(10);
        link.on_sent(100_000, false, now);
        link.on_ack(7, now + MS * 20);
        assert_eq!(link.in_flight_bytes(), 100_000);
        link.on_ack(1, now + MS * 30);
        link.on_ack(1, now + MS * 30);
        link.on_ack(0, now + MS * 40);
        assert!(link.is_idle());
        assert_eq!(link.bandwidth.samples.len(), 1);
    }

    #[test]
    fn falls_back_for_clients_without_acks_and_still_accepts_late_ones() {
        let start = Instant::now();
        let mut link = Link::new(start);
        link.set_ceiling(HIGH);
        link.on_sent(1000, true, start);
        assert!(!link.permits(false, start + MS * 900));
        assert!(link.permits(false, start + MS * 1000), "times out");
        assert_eq!(link.mode, Mode::Legacy);

        let mut link = Link::new(start);
        link.on_sent(1000, true, start);
        link.on_other_message();
        assert!(link.permits(true, start));
        link.on_sent(1000, false, start);
        assert!(!link.take_ping(1, start));
        link.on_ack(1, start);
        assert_eq!(link.mode, Mode::Active);
        link.on_other_message();
        assert_eq!(link.mode, Mode::Active);
    }

    #[test]
    fn small_frames_on_an_idle_link_do_not_change_the_estimate() {
        let (mut link, mut now) = active(5);
        for seq in 0..8 {
            link.on_sent(70_000, false, now);
            now += MS * 10;
            link.on_ack(seq + 1, now);
        }
        let before = link.bandwidth();
        for seq in 8..20 {
            now += MS * 100;
            link.on_sent(1_000, false, now);
            now += MS * 30;
            link.on_ack(seq + 1, now);
        }
        assert_eq!(link.bandwidth(), before);
    }

    #[test]
    fn frames_after_idle_neither_raise_nor_easily_lower_the_estimate() {
        let (mut link, mut now) = active(50);
        link.on_sent(125_000, false, now);
        now += MS * 1050;
        link.on_ack(1, now);
        for (seq, transfer) in [(1, 10), (2, 400)] {
            now += MS * 2000;
            link.on_sent(20_000, false, now);
            now += MS * (50 + transfer);
            link.on_ack(seq + 1, now);
            assert_eq!(link.bandwidth(), Some(1_000_000.0), "transfer {transfer} ms");
        }
        now += MS * 2000;
        link.on_sent(20_000, false, now);
        link.on_ack(4, now + MS * 850);
        assert!(link.bandwidth().unwrap() < 800_000.0);
    }

    /// A link of 3 Mbit/s that carries 37.5 KB at once after each pause.
    #[test]
    fn burst_credit_after_short_pauses_does_not_raise_the_estimate() {
        let (mut link, mut now) = active(50);
        link.on_sent(375_000, false, now);
        now += MS * 1050;
        link.on_ack(1, now);
        for seq in 1..50 {
            // Another picture waits for each frame to arrive.
            link.on_sent(56_250, false, now);
            link.permits(false, now + MS * 10);
            now += MS * 100;
            link.on_ack(seq + 1, now);
            now += MS * 50;
            assert!((link.bandwidth().unwrap() - 3_000_000.0).abs() < 300_000.0, "{:?}", link.bandwidth());
        }
    }

    #[test]
    fn tiny_frames_that_queue_leave_the_estimate_at_its_floor() {
        let (mut link, mut now) = active(5);
        link.on_sent(70_000, false, now);
        now += MS * 20;
        link.on_ack(1, now);
        for _ in 1..10 {
            link.on_sent(30, false, now);
        }
        for seq in 1..10 {
            now += MS * 200;
            link.on_ack(seq + 1, now);
        }
        assert_eq!(link.bandwidth(), Some(MIN_BANDWIDTH));
        assert_eq!((link.target_bitrate(), link.frame_target()), (150_000, MIN_FRAME_BYTES));
    }

    /// Even after idle, when burst credit may have carried a part of it.
    #[test]
    fn a_frame_far_above_its_target_raises_the_estimate_at_once() {
        let (mut link, mut now) = active(50);
        link.on_sent(25_000, false, now);
        now += MS * 1050;
        link.on_ack(1, now);
        assert_eq!(link.bandwidth(), Some(200_000.0));
        for (seq, bytes, expected) in [(1, 10_000, 200_000.0), (2, 75_000, 1_000_000.0)] {
            now += MS * 2000;
            link.on_sent(bytes, false, now);
            now += MS * 150;
            link.on_ack(seq + 1, now);
            assert_eq!(link.bandwidth().map(f64::round), Some(expected), "{bytes} bytes");
        }
    }

    #[test]
    fn slow_samples_before_a_frame_far_above_its_target_are_forgotten() {
        let (mut link, mut now) = active(50);
        for seq in 0..4 {
            link.on_sent(25_000, false, now);
            now += MS * 1050;
            link.on_ack(seq + 1, now);
        }
        link.on_sent(75_000, false, now);
        link.on_ack(5, now + MS * 150);
        assert_eq!(link.bandwidth().map(f64::round), Some(1_000_000.0 * RAISE_FACTOR));
    }

    #[test]
    fn longer_path_is_accepted_after_three_measurements() {
        let (mut link, mut now) = active(10);
        link.on_sent(50_000, false, now);
        now += MS * 15;
        link.on_ack(1, now);
        for ts in 2..5 {
            assert_eq!(link.round_trip.min(), Some(MS * 10));
            now += MS * 6000;
            assert!(link.take_ping(ts, now));
            now += MS * 160;
            link.on_pong(ts, now);
        }
        assert_eq!(link.round_trip.min(), Some(MS * 160));
    }

    #[test]
    fn continuous_video_pauses_for_a_round_trip_measurement() {
        let (mut link, now) = active(10);
        link.on_sent(50_000, false, now);
        let now = now + MS * 15;
        link.on_ack(1, now);
        link.on_sent(100, false, now);
        assert!(link.permits(false, now));
        assert!(!link.permits(false, now + MAX_PING_AGE));
        link.on_ack(2, now + MAX_PING_AGE);
        assert!(link.take_ping(9, now + MAX_PING_AGE));
        link.on_sent(100, false, now + MAX_PING_AGE);
        assert!(link.permits(false, now + MAX_PING_AGE));
    }
}
