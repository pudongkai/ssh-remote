//! Runs `Stream` and `LinkControl` against a simulated link and client on a
//! virtual clock.

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;

use super::link::LinkControl;
use super::stream::{request_keyframe, Output, Step, Stream, StreamSettings};
use super::test_support::{gray_frame, text_page_luma};
use super::{openh264_factory, EncodedFrame, EncoderFactory, EncoderSettings, FakePicture, RawFrame, VideoEncoder};

const MS: Duration = Duration::from_millis(1);
const CONTROL_BYTES: usize = 60;
const CLIENT_PING: u64 = 2_000;
/// How often the test measures the round trip a user would see.
const PROBE: u64 = 100;
/// What a real client and the processes in between add.
const PROCESSING: Duration = Duration::from_millis(3);
const ENCODE_TIME: Duration = Duration::from_millis(12);

/// Bandwidth in kbit/s (0 = unlimited) and added round trip of the link.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Net {
    pub kbps: u32,
    pub rtt_ms: u32,
}

pub const FAST: Net = Net { kbps: 0, rtt_ms: 4 };
pub const M3: Net = Net { kbps: 3_000, rtt_ms: 50 };
pub const M1: Net = Net { kbps: 1_000, rtt_ms: 150 };

/// What travels from host to client.
enum Packet {
    Video { seq: u64, sent: Duration, output: Output },
    Ping(u64),
    /// Reply to the test's own measurement started at this time.
    Probe(Duration),
}

/// What travels back.
enum Reply {
    Ack(u64),
    Pong(u64),
    Probe(Duration),
    Ping,
}

/// A frame as the client got it.
pub struct Arrival {
    pub at: Duration,
    /// Time since the encoder finished it.
    pub trip: Duration,
    pub bytes: usize,
    pub keyframe: bool,
    pub size: (u32, u32),
}

/// Host-to-client direction: a FIFO drained at the link's rate.
struct Pipe {
    net: Net,
    /// Time of unused capacity an idle link may catch up on.
    credit: Duration,
    budget: f64,
    queue: VecDeque<(f64, Packet)>,
    /// Transmitted, arriving after half a round trip.
    flying: VecDeque<(Duration, Packet)>,
}

impl Pipe {
    fn tick(&mut self, now: Duration) {
        let per_ms = f64::from(self.net.kbps) / 8.0;
        self.budget += per_ms;
        while let Some((left, _)) = self.queue.front_mut() {
            if self.net.kbps != 0 && *left > self.budget {
                *left -= self.budget;
                self.budget = 0.0;
                return;
            }
            self.budget -= *left;
            let (_, packet) = self.queue.pop_front().expect("front exists");
            self.flying.push_back((now + half(self.net), packet));
        }
        // Also resets what an unlimited link took from the budget.
        self.budget = self.budget.clamp(0.0, per_ms * (self.credit.as_millis() as f64).max(1.0));
    }
}

fn half(net: Net) -> Duration {
    MS * net.rtt_ms / 2
}

/// What is on the host's screen at a given millisecond, if it just changed.
pub type Screen = Box<dyn FnMut(u64) -> Option<RawFrame>>;

/// Called with an arrival's index and its data.
pub type Decode = Box<dyn FnMut(usize, &[u8])>;

pub struct Sim {
    pub now: Duration,
    epoch: Instant,
    pub link: LinkControl,
    pub stream: Stream,
    pub keyframe_requested: Arc<AtomicBool>,
    pipe: Pipe,
    replies: VecDeque<(Duration, Reply)>,
    /// Largest extra delay of each acknowledgement.
    pub jitter_ms: u32,
    random: u32,
    busy: Option<(Duration, Output)>,
    /// Extra time the first frame of each size takes, as graphics cards need to
    /// start an encoder.
    pub start_time: Duration,
    /// Time each frame takes from the screen to the send queue.
    pub encode_time: Duration,
    encoded_size: (u32, u32),
    pub arrivals: Vec<Arrival>,
    /// (time of arrival, round trip) of each measurement.
    pub rtts: Vec<(Duration, Duration)>,
    pub decode: Option<Decode>,
}

impl Sim {
    pub fn new(net: Net, credit_ms: u32, settings: StreamSettings, factory: EncoderFactory) -> Self {
        let epoch = Instant::now();
        let link = LinkControl::new(epoch);
        let keyframe_requested = Arc::new(AtomicBool::new(false));
        let stream = Stream::new(settings, factory, link.clone(), keyframe_requested.clone());
        Sim {
            now: Duration::ZERO,
            epoch,
            link,
            stream,
            keyframe_requested,
            pipe: Pipe { net, credit: MS * credit_ms, budget: 0.0, queue: VecDeque::new(), flying: VecDeque::new() },
            replies: VecDeque::from([(MS * net.rtt_ms, Reply::Ack(0)), (MS * net.rtt_ms, Reply::Ping)]),
            jitter_ms: 0,
            random: 12345,
            busy: None,
            start_time: Duration::ZERO,
            encode_time: ENCODE_TIME,
            encoded_size: (0, 0),
            arrivals: Vec::new(),
            rtts: Vec::new(),
            decode: None,
        }
    }

    pub fn set_net(&mut self, net: Net) {
        self.pipe.net = net;
    }

    pub fn instant(&self) -> Instant {
        self.epoch + self.now
    }

    /// Continues with another stream on the same connection.
    pub fn restart_stream(&mut self, settings: StreamSettings, factory: EncoderFactory) {
        self.busy = None;
        self.stream = Stream::new(settings, factory, self.link.clone(), self.keyframe_requested.clone());
    }

    /// Runs for `ms` milliseconds.
    pub fn run(&mut self, ms: u64, screen: &mut Screen) {
        for _ in 0..ms {
            let now = self.now.as_millis() as u64;
            if let Some(frame) = screen(now) {
                self.stream.offer(frame, self.instant());
            }
            if now.is_multiple_of(PROBE) {
                self.reply(Reply::Probe(self.now));
            }
            if now.is_multiple_of(CLIENT_PING) {
                self.reply(Reply::Ping);
            }
            self.pipe.tick(self.now);
            self.deliver_to_client();
            self.deliver_to_host();
            self.step_host();
            self.now += MS;
        }
    }

    fn reply(&mut self, reply: Reply) {
        self.random = self.random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let jitter = MS * if self.jitter_ms == 0 { 0 } else { (self.random >> 16) % self.jitter_ms };
        let at = self.now + half(self.pipe.net) + PROCESSING + jitter;
        // In order, like the stream it stands for.
        let at = self.replies.back().map_or(at, |last| at.max(last.0));
        self.replies.push_back((at, reply));
    }

    fn deliver_to_client(&mut self) {
        while self.pipe.flying.front().is_some_and(|f| f.0 <= self.now) {
            match self.pipe.flying.pop_front().expect("front exists").1 {
                Packet::Video { seq, sent, output } => {
                    if let Some(decode) = &mut self.decode {
                        decode(self.arrivals.len(), &output.encoded.data);
                    }
                    self.arrivals.push(Arrival {
                        at: self.now,
                        trip: self.now - sent,
                        bytes: output.encoded.data.len(),
                        keyframe: output.encoded.keyframe,
                        size: (output.width, output.height),
                    });
                    self.reply(Reply::Ack(seq + 1));
                }
                Packet::Ping(ts) => self.reply(Reply::Pong(ts)),
                Packet::Probe(start) => self.rtts.push((self.now, self.now - start)),
            }
        }
    }

    fn deliver_to_host(&mut self) {
        let now = self.instant();
        while self.replies.front().is_some_and(|r| r.0 <= self.now) {
            let mut link = self.link.lock();
            match self.replies.pop_front().expect("front exists").1 {
                Reply::Ack(next_seq) => link.on_ack(next_seq, now),
                Reply::Pong(ts) => link.on_pong(ts, now),
                Reply::Probe(start) => self.pipe.queue.push_back((CONTROL_BYTES as f64, Packet::Probe(start))),
                Reply::Ping => {}
            }
            let ts = self.now.as_micros() as u64;
            if link.take_ping(ts, now) {
                self.pipe.queue.push_back((CONTROL_BYTES as f64, Packet::Ping(ts)));
            }
        }
    }

    fn step_host(&mut self) {
        if self.busy.as_ref().is_some_and(|b| b.0 <= self.now) {
            let (_, output) = self.busy.take().expect("busy");
            let bytes = output.encoded.data.len();
            let seq = self.link.lock().on_sent(bytes, output.encoded.keyframe, self.instant());
            self.pipe.queue.push_back((bytes as f64, Packet::Video { seq, sent: self.now, output }));
        }
        if self.busy.is_none() {
            match self.stream.step(self.instant()) {
                Step::Send(output) => {
                    let size = (output.width, output.height);
                    let started = std::mem::replace(&mut self.encoded_size, size) != size;
                    let time = self.encode_time + if started { self.start_time } else { Duration::ZERO };
                    self.busy = Some((self.now + time, output));
                }
                Step::Wait(_) => {}
                Step::Failed => panic!("no encoder"),
            }
        }
    }

    pub fn arrived(&self, from_ms: u64, to_ms: u64) -> impl Iterator<Item = &Arrival> {
        self.arrivals.iter().filter(move |a| (from_ms..to_ms).contains(&(a.at.as_millis() as u64)))
    }

    pub fn fps(&self, from_ms: u64, to_ms: u64) -> f64 {
        self.arrived(from_ms, to_ms).count() as f64 * 1000.0 / (to_ms - from_ms) as f64
    }

    pub fn kbps(&self, from_ms: u64, to_ms: u64) -> f64 {
        self.arrived(from_ms, to_ms).map(|a| a.bytes).sum::<usize>() as f64 * 8.0 / (to_ms - from_ms) as f64
    }

    /// Sorted times in ms that frames arriving in this period took.
    pub fn sorted_trips(&self, from_ms: u64, to_ms: u64) -> Vec<u64> {
        let mut trips: Vec<u64> = self.arrived(from_ms, to_ms).map(|a| a.trip.as_millis() as u64).collect();
        trips.sort_unstable();
        trips
    }

    /// Sorted round trips in ms of measurements that ended in this period.
    pub fn sorted_rtts(&self, from_ms: u64, to_ms: u64) -> Vec<u64> {
        let in_period = |at: &Duration| (from_ms..to_ms).contains(&(at.as_millis() as u64));
        let mut rtts: Vec<u64> = self.rtts.iter().filter(|(at, _)| in_period(at)).map(|r| r.1.as_millis() as u64).collect();
        rtts.sort_unstable();
        assert!(!rtts.is_empty(), "no round trip measured");
        rtts
    }
}

pub fn percentile(sorted: &[u64], percent: usize) -> u64 {
    sorted[(sorted.len() * percent / 100).min(sorted.len() - 1)]
}

/// Encoder whose output size follows a rule: `(frame target, pixels) -> bytes`.
pub struct FakeEncoder {
    settings: EncoderSettings,
    size_rule: fn(u32, u32) -> u32,
}

/// Settings of every encoder built by a `fake_factory`.
pub type Built = Arc<Mutex<Vec<EncoderSettings>>>;

pub fn fake_factory(size_rule: fn(u32, u32) -> u32) -> (EncoderFactory, Built) {
    let built = Built::default();
    let log = built.clone();
    let factory: EncoderFactory = Box::new(move |settings| {
        log.lock().unwrap().push(settings);
        Ok(Box::new(FakeEncoder { settings, size_rule }))
    });
    (factory, built)
}

impl VideoEncoder for FakeEncoder {
    fn encode(&mut self, _frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
        let pixels = self.settings.width * self.settings.height;
        let target = self.settings.bitrate / 8 / self.settings.fps;
        // About what both real encoders need for a page of text.
        let bytes = if force { pixels / 18 } else { (self.size_rule)(target, pixels) };
        Ok(Some(EncodedFrame { data: vec![0; bytes as usize], keyframe: force }))
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        self.settings.bitrate = bps;
        Ok(())
    }

    fn paces_minor_changes(&self) -> bool {
        false
    }
}

pub const WIDTH: u32 = 2560;
pub const HEIGHT: u32 = 1440;
pub const HIGH: StreamSettings = StreamSettings { fps: 30, bits_per_pixel: 0.15 };

/// A screen of `WIDTH x HEIGHT` that changes completely `fps` times a second
/// while `active` says so.
pub fn changing(fps: u64, active: fn(u64) -> bool) -> Screen {
    let mut shown = None;
    Box::new(move |now| {
        let frame = now * fps / 1000;
        if !active(now) || shown == Some(frame) {
            return None;
        }
        shown = Some(frame);
        Some(RawFrame::on_gpu(WIDTH, HEIGHT, Arc::new(FakePicture(None)), now).unwrap())
    })
}

pub fn scrolling(speed: u64, active: fn(u64) -> bool) -> Screen {
    scrolling_at((WIDTH, HEIGHT), speed, active)
}

/// A page of text that scrolls by `speed` rows per second while `active`, up
/// and down again at its ends.
pub fn scrolling_at((width, height): (u32, u32), speed: u64, active: fn(u64) -> bool) -> Screen {
    const ROWS: usize = 8_000;
    let row = width as usize;
    let page = text_page_luma(width, height + ROWS as u32, 0);
    let (mut position, mut shown) = (0, None);
    Box::new(move |now| {
        position += if active(now) { speed } else { 0 };
        let along = (position / 1000) as usize % (2 * ROWS);
        let scroll = along.min(2 * ROWS - along);
        if !now.is_multiple_of(33) || shown == Some(scroll) {
            return None;
        }
        shown = Some(scroll);
        Some(gray_frame(width, height, page[scroll * row..][..row * height as usize].to_vec()))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;

    /// Encoder output that always meets the target.
    const EXACT: fn(u32, u32) -> u32 = |target, _| target;

    fn sim(net: Net, credit_ms: u32, size_rule: fn(u32, u32) -> u32) -> (Sim, Built) {
        let (factory, built) = fake_factory(size_rule);
        (Sim::new(net, credit_ms, HIGH, factory), built)
    }

    /// Encodes like a graphics card does a scrolling page: frames vary around
    /// the target, and a keyframe at the preset's bitrate is huge.
    struct Uneven {
        settings: EncoderSettings,
        frames: usize,
        varies: &'static [u32],
    }

    impl VideoEncoder for Uneven {
        fn encode(&mut self, _frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            let EncoderSettings { width, height, fps, bitrate, max_bitrate } = self.settings;
            let percent = self.varies[self.frames % self.varies.len()];
            self.frames += 1;
            let bytes = match force {
                true if bitrate >= max_bitrate => width * height / 8,
                true => width * height / 48,
                false => bitrate / 8 / fps * percent / 100,
            };
            Ok(Some(EncodedFrame { data: vec![0; bytes as usize], keyframe: force }))
        }

        fn set_bitrate(&mut self, bps: u32) -> Result<()> {
            self.settings.bitrate = bps;
            Ok(())
        }
    }

    const SCROLLING: &[u32] = &[60, 20, 30, 90, 145, 50, 150, 130, 40, 160, 165, 100, 20, 150, 60];
    /// Some content needs far less than the target for a while.
    const LIGHT_AND_HEAVY: &[u32] = &[
        30, 35, 30, 40, 35, 30, 25, 30, 35, 30, 40, 35, 30, 25, 30, 35, 30, 40, 35, 30, 25, 150, 160, 155, 150, 170, 160, 150, 155,
        165, 150, 160, 155, 150, 170, 160, 150, 155, 165,
    ];

    fn uneven(net: Net, credit_ms: u32, varies: &'static [u32]) -> Sim {
        let factory: EncoderFactory = Box::new(move |settings| Ok(Box::new(Uneven { settings, frames: 0, varies })));
        let mut sim = Sim::new(net, credit_ms, HIGH, factory);
        (sim.start_time, sim.encode_time) = (MS * 450, MS * 45);
        sim
    }

    /// Scrolls for a minute, with pauses between the frames in which a link may
    /// save up burst credit.
    fn check_uneven(net: Net, credit_ms: u32, varies: &'static [u32], source_fps: u64) {
        let mut sim = uneven(net, credit_ms, varies);
        let mut screen = changing(source_fps, |_| true);
        sim.run(5_000, &mut screen);
        let mut highest = 0;
        for _ in 0..55 {
            sim.run(1_000, &mut screen);
            highest = highest.max(target_kbps(&sim));
        }
        let rtts = sim.sorted_rtts(5_000, 60_000);
        let (median, p95) = (percentile(&rtts, 50), percentile(&rtts, 95));
        let (sizes, fps) = (sizes(&sim, 5_000, 60_000), sim.fps(5_000, 60_000));
        println!("{net:?} credit {credit_ms}, {source_fps}/s: rtt {median}/{p95}, {fps:.1} fps, target up to {highest}, {sizes:?}");
        assert!(sizes.windows(2).all(|pair| pair[1] < pair[0]), "the size went up again");
        assert!(highest < net.kbps * 13 / 10, "bandwidth overestimated");
        let (min_fps, over) = if net == M3 { (7.5, 100) } else { (5.0, 150) };
        assert!(fps >= min_fps);
        assert!(median <= u64::from(net.rtt_ms) + over && p95 <= u64::from(net.rtt_ms) + 2 * over);
    }

    #[test]
    fn uneven_frames_keep_their_size_on_a_slow_link() {
        for varies in [SCROLLING, LIGHT_AND_HEAVY] {
            for credit in [0, 100] {
                for source_fps in [15, 30] {
                    check_uneven(M3, credit, varies, source_fps);
                    check_uneven(M1, credit, varies, source_fps);
                }
            }
        }
    }

    /// A link that gets faster is noticed while the picture keeps changing, even
    /// if the encoder leaves gaps between the frames.
    #[test]
    fn a_faster_link_is_noticed_while_scrolling() {
        for credit in [0, 100] {
            for encode_ms in [12, 45] {
                for (kbps, rtt_ms) in [(8_000, 4), (8_000, 30), (10_000, 80), (15_000, 4), (10_000, 150)] {
                    let mut sim = uneven(M3, credit, SCROLLING);
                    sim.encode_time = MS * encode_ms;
                    let mut screen = changing(30, |_| true);
                    sim.run(15_000, &mut screen);
                    sim.set_net(Net { kbps, rtt_ms });
                    sim.run(25_000, &mut screen);
                    let mut targets: Vec<u32> = (0..20)
                        .map(|_| {
                            sim.run(500, &mut screen);
                            target_kbps(&sim)
                        })
                        .collect();
                    targets.sort_unstable();
                    let sizes = sizes(&sim, 40_000, 50_000);
                    println!("{kbps} kbps {rtt_ms} ms, credit {credit}, encoding {encode_ms} ms: target {}, {sizes:?}", targets[10]);
                    assert!(targets[10] > kbps * 11 / 20, "stuck at a low bandwidth");
                    assert_eq!(sizes, [(WIDTH, HEIGHT)]);
                }
            }
        }
    }

    fn target_kbps(sim: &Sim) -> u32 {
        sim.link.lock().target_bitrate() / 1000
    }

    #[test]
    fn weak_links_stay_responsive_and_busy() {
        for credit in [0, 100] {
            for (net, min_fps, over) in [(M3, 8.0, 100), (M1, 5.0, 150)] {
                let (mut sim, _) = sim(net, credit, EXACT);
                sim.run(30_000, &mut changing(30, |_| true));
                let rtts = sim.sorted_rtts(5_000, 30_000);
                let (median, p95) = (percentile(&rtts, 50), percentile(&rtts, 95));
                let (fps, kbps) = (sim.fps(5_000, 30_000), sim.kbps(5_000, 30_000));
                println!("{net:?} credit {credit}: rtt {median}/{p95}/{} ms, {fps:.1} fps, {kbps:.0} kbps", rtts.last().unwrap());
                let rtt = u64::from(net.rtt_ms);
                assert!(median <= rtt + over && p95 <= rtt + 2 * over, "rtt {median}/{p95}");
                assert!(fps >= min_fps, "{fps} fps");
                assert!(kbps >= 0.6 * f64::from(net.kbps), "{kbps} kbps");
            }
        }
    }

    #[test]
    fn a_long_fast_path_is_not_taken_for_a_weak_link() {
        for credit in [0, 100] {
            let (mut sim, _) = sim(Net { kbps: 0, rtt_ms: 154 }, credit, EXACT);
            let mut screen = changing(30, |_| true);
            for _ in 0..25 {
                sim.run(1_000, &mut screen);
                assert!(target_kbps(&sim) >= 16_588 * 8 / 10, "{} kbps", target_kbps(&sim));
            }
            println!("{:.1} fps", sim.fps(5_000, 25_000));
        }
    }

    #[test]
    fn recovers_when_the_link_gets_fast() {
        // At 9 fps the picture never fills the link by itself.
        for source_fps in [30, 9] {
            let (mut fast, _) = sim(FAST, 100, EXACT);
            fast.run(30_000, &mut changing(source_fps, |_| true));
            let (fps, kbps) = (fast.fps(10_000, 30_000), fast.kbps(10_000, 30_000));

            let (mut sim, _) = sim(M1, 100, EXACT);
            let mut screen = changing(source_fps, |_| true);
            sim.run(20_000, &mut screen);
            sim.set_net(FAST);
            sim.run(10_000, &mut screen);
            assert_eq!(target_kbps(&sim), 16_588);
            sim.run(20_000, &mut screen);
            for start in (30_000..50_000).step_by(5_000) {
                assert!(sim.fps(start, start + 5_000) >= 0.8 * fps, "{} fps", sim.fps(start, start + 5_000));
                assert!(sim.kbps(start, start + 5_000) >= 0.8 * kbps, "{} kbps", sim.kbps(start, start + 5_000));
            }
        }
    }

    #[test]
    fn a_link_that_slows_down_is_noticed_quickly() {
        for credit in [0, 100] {
            for size_rule in [EXACT, |target, _| target.min(35_000), |target, _| target.min(20_000)] {
                let (mut sim, _) = sim(FAST, credit, size_rule);
                let mut screen = changing(30, |_| true);
                sim.run(20_000, &mut screen);
                sim.set_net(M3);
                sim.run(30_000, &mut screen);
                let all = sim.sorted_rtts(20_000, 50_000);
                let later = sim.sorted_rtts(23_000, 50_000);
                let (median, p95) = (percentile(&later, 50), percentile(&later, 95));
                println!("credit {credit}: {median}/{p95} ms, max {}", all.last().unwrap());
                assert!(median <= 150 && p95 <= 250, "rtt {median}/{p95}");
                assert!(*all.last().unwrap() <= 2_000);
            }
        }
    }

    #[test]
    fn a_longer_path_lowers_the_target_only_for_a_while() {
        let (mut sim, _) = sim(FAST, 100, EXACT);
        let mut screen = changing(30, |_| true);
        sim.run(10_000, &mut screen);
        sim.set_net(Net { kbps: 0, rtt_ms: 150 });
        sim.run(15_000, &mut screen);
        assert_eq!(target_kbps(&sim), 16_588);
    }

    #[test]
    fn jitter_and_small_frames_do_not_lower_the_target() {
        let (factory, _) = fake_factory(EXACT);
        let mut sim = Sim::new(FAST, 100, StreamSettings { fps: 60, ..HIGH }, factory);
        sim.jitter_ms = 20;
        let small: EncoderFactory = fake_factory(|_, _| 2_000).0;
        sim.run(3_000, &mut changing(60, |_| true));
        sim.restart_stream(StreamSettings { fps: 60, ..HIGH }, small);
        let preset = sim.link.lock().frame_target();
        for _ in 0..20 {
            sim.run(500, &mut changing(60, |_| true));
            assert_eq!(sim.link.lock().frame_target(), preset);
        }
        sim.restart_stream(StreamSettings { fps: 60, ..HIGH }, fake_factory(EXACT).0);
        for _ in 0..20 {
            sim.run(500, &mut changing(60, |_| true));
            assert_eq!(sim.link.lock().frame_target(), preset);
        }
    }

    /// A cursor or some typing on a fast but unsteady network.
    #[test]
    fn heavy_jitter_and_tiny_frames_do_not_lower_the_target() {
        for bytes in [300, 1_000, 3_000] {
            let (mut sim, _) = scripted(FAST, &[Call::Bytes(200_000), Call::Bytes(bytes)]);
            let preset = 69_120;
            let mut screen = changing(30, |_| true);
            sim.run(1_000, &mut screen);
            sim.jitter_ms = 100;
            for _ in 0..100 {
                sim.run(100, &mut screen);
                assert_eq!(sim.link.lock().frame_target(), preset, "{bytes} bytes");
            }
        }
    }

    #[test]
    fn a_stall_with_tiny_frames_does_not_lower_the_target() {
        let (mut sim, _) = scripted(FAST, &[Call::Bytes(200_000), Call::Bytes(300)]);
        let mut screen = changing(30, |_| true);
        for stall in [70, 170, 400, 1_000] {
            sim.run(1_000, &mut screen);
            sim.replies.push_back((sim.now + MS * stall, Reply::Ping));
            sim.run(1_000, &mut screen);
            assert_eq!(sim.link.lock().frame_target(), 69_120, "after {stall} ms");
        }
    }

    /// The encoder cannot get below twice the target whatever it is set to.
    #[test]
    fn an_encoder_above_its_target_is_not_rebuilt() {
        let (mut sim, built) = sim(M1, 100, |target, _| target * 2);
        sim.run(30_000, &mut changing(30, |_| true));
        assert!(built.lock().unwrap().len() <= 2, "only the picture got smaller");
    }

    #[test]
    fn static_screen_gets_no_periodic_keyframe_and_repeated_requests_get_one() {
        let (mut sim, _) = sim(M1, 100, EXACT);
        let mut screen = changing(30, |now| now < 100);
        sim.run(40_000, &mut screen);
        assert_eq!(sim.arrivals.iter().filter(|a| a.keyframe).count(), 1);
        let before = sim.arrivals.len();
        for _ in 0..3 {
            request_keyframe(&sim.keyframe_requested, &sim.link);
            sim.run(200, &mut screen);
            assert!(sim.link.lock().keyframe_in_flight());
        }
        sim.run(5_000, &mut screen);
        assert_eq!(sim.arrivals[before..].iter().filter(|a| a.keyframe).count(), 1);
        assert!(sim.arrivals[before].keyframe, "the next frame");
    }

    /// Encoder that does what `outputs` says for each call, in order, and then
    /// always what it says last.
    struct Scripted {
        outputs: Arc<Mutex<VecDeque<Call>>>,
        calls: Arc<Mutex<Vec<bool>>>,
    }

    #[derive(Clone, Copy)]
    enum Call {
        Bytes(usize),
        Skip,
        Fail,
    }

    impl VideoEncoder for Scripted {
        fn encode(&mut self, _frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            self.calls.lock().unwrap().push(force);
            let mut outputs = self.outputs.lock().unwrap();
            let output = if outputs.len() > 1 { outputs.pop_front().unwrap() } else { outputs[0] };
            match output {
                Call::Bytes(bytes) => Ok(Some(EncodedFrame { data: vec![0; bytes], keyframe: force })),
                Call::Skip => Ok(None),
                Call::Fail => anyhow::bail!("scripted failure"),
            }
        }

        fn set_bitrate(&mut self, _bps: u32) -> Result<()> {
            Ok(())
        }
    }

    /// Also returns whether each call asked for a keyframe.
    fn scripted(net: Net, outputs: &[Call]) -> (Sim, Arc<Mutex<Vec<bool>>>) {
        let (outputs, calls) = (Arc::new(Mutex::new(outputs.iter().copied().collect())), Arc::<Mutex<Vec<bool>>>::default());
        let log = calls.clone();
        let factory: EncoderFactory =
            Box::new(move |_| Ok(Box::new(Scripted { outputs: outputs.clone(), calls: log.clone() })));
        (Sim::new(net, 100, HIGH, factory), calls)
    }

    fn one_picture() -> Screen {
        changing(30, |now| now == 0)
    }

    #[test]
    fn skipped_keyframes_are_retried_at_the_frame_rate() {
        let (mut sim, calls) = scripted(FAST, &[Call::Skip]);
        sim.run(1_000, &mut one_picture());
        let calls = calls.lock().unwrap();
        assert!((20..=31).contains(&calls.len()) && calls.iter().all(|&force| force), "{} calls", calls.len());
    }

    #[test]
    fn still_picture_survives_an_encoder_failure() {
        let (mut sim, _) = scripted(FAST, &[Call::Bytes(100_000), Call::Fail, Call::Bytes(100_000)]);
        let mut screen = one_picture();
        sim.run(500, &mut screen);
        request_keyframe(&sim.keyframe_requested, &sim.link);
        sim.run(3_000, &mut screen);
        assert!(sim.arrivals.len() >= 2 && sim.arrivals[1].keyframe);

        let (mut sim, calls) = scripted(FAST, &[Call::Fail]);
        sim.run(20_000, &mut one_picture());
        assert_eq!(calls.lock().unwrap().len(), 4, "gives up after a few attempts");
    }

    /// A client asks for a keyframe during each encoding.
    struct Requested(Arc<AtomicBool>);

    impl VideoEncoder for Requested {
        fn encode(&mut self, _frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            self.0.store(true, Ordering::Relaxed);
            Ok(Some(EncodedFrame { data: vec![0; 1_000], keyframe: force }))
        }

        fn set_bitrate(&mut self, _bps: u32) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_request_during_a_keyframe_is_answered_by_it() {
        let now = Instant::now();
        let flag = Arc::new(AtomicBool::new(false));
        let encoder_flag = flag.clone();
        let factory: EncoderFactory = Box::new(move |_| Ok(Box::new(Requested(encoder_flag.clone()))));
        let mut stream = Stream::new(HIGH, factory, LinkControl::new(now), flag.clone());
        for keyframe in [true, false] {
            stream.offer(one_picture()(0).unwrap(), now);
            let Step::Send(output) = stream.step(now) else { panic!("no output") };
            assert_eq!((output.encoded.keyframe, flag.load(Ordering::Relaxed)), (keyframe, !keyframe));
        }
    }

    /// The first frame leaves before any round trip is known.
    #[test]
    fn a_small_first_frame_on_a_long_path_is_not_taken_for_a_weak_link() {
        for bytes in [1_000, 20_000, 60_000, 200_000] {
            for start in [0, 2_000] {
                let (mut sim, _) = scripted(Net { kbps: 0, rtt_ms: 150 }, &[Call::Bytes(bytes), Call::Bytes(60_000)]);
                sim.run(start.max(1), &mut one_picture());
                let mut screen = changing(30, |_| true);
                for _ in 0..50 {
                    sim.run(100, &mut screen);
                    assert!(target_kbps(&sim) >= 13_270, "first frame {bytes}: {} kbps", target_kbps(&sim));
                }
                assert!(sim.arrivals.iter().all(|a| a.size == (WIDTH, HEIGHT)));
            }
        }
    }

    #[test]
    fn a_new_stream_keeps_the_estimate() {
        let (mut sim, _) = sim(M1, 100, EXACT);
        let mut screen = changing(30, |_| true);
        sim.run(10_000, &mut screen);
        let (factory, built) = fake_factory(EXACT);
        sim.restart_stream(StreamSettings { fps: 60, bits_per_pixel: 0.2 }, factory);
        sim.run(10_000, &mut screen);
        assert!(built.lock().unwrap()[0].bitrate / 60 / 8 < 15_000, "starts at the link's rate");
        let rtts = sim.sorted_rtts(13_000, 20_000);
        assert!(percentile(&rtts, 50) <= 300);
        assert!(sim.arrivals.iter().all(|a| a.size == (WIDTH, HEIGHT)), "this encoder needs no smaller pictures");
    }

    /// About what hardware encoders need at least for a fast scrolling page.
    const HARD_TO_SQUEEZE: fn(u32, u32) -> u32 = |target, pixels| target.max(pixels / 80);

    fn sizes(sim: &Sim, from_ms: u64, to_ms: u64) -> Vec<(u32, u32)> {
        let mut sizes: Vec<_> = sim.arrived(from_ms, to_ms).map(|a| a.size).collect();
        sizes.dedup();
        sizes
    }

    #[test]
    fn hard_pictures_shrink_and_return_to_full_size_on_a_fast_link() {
        for (net, size, min_fps) in [(M3, (1920, 1080), 8.0), (M1, (1280, 720), 5.0)] {
            let (mut sim, built) = sim(net, 100, HARD_TO_SQUEEZE);
            let mut screen = changing(30, |_| true);
            sim.run(20_000, &mut screen);
            assert_eq!(sizes(&sim, 5_000, 20_000), [size]);
            assert!(sim.fps(5_000, 20_000) >= min_fps);
            assert_eq!(built.lock().unwrap().len(), 2, "one change of size");
            sim.set_net(FAST);
            sim.run(20_000, &mut screen);
            assert_eq!(sizes(&sim, 30_000, 40_000), [(WIDTH, HEIGHT)]);
        }
    }

    #[test]
    fn a_new_stream_keeps_the_scale() {
        let (mut sim, _) = sim(M1, 100, HARD_TO_SQUEEZE);
        let mut screen = changing(30, |_| true);
        sim.run(10_000, &mut screen);
        let before = sim.arrivals.len();
        sim.restart_stream(StreamSettings { fps: 60, bits_per_pixel: 0.2 }, fake_factory(HARD_TO_SQUEEZE).0);
        sim.run(5_000, &mut screen);
        assert!(sim.arrivals[before + 2..].iter().all(|a| a.size == (1280, 720)));
    }

    #[test]
    fn one_big_change_does_not_shrink_the_picture() {
        let (mut sim, built) = sim(M1, 100, HARD_TO_SQUEEZE);
        sim.run(20_000, &mut changing(30, |now| now % 5_000 < 30));
        assert_eq!(built.lock().unwrap().len(), 1);
    }

    #[test]
    fn still_screen_on_a_fast_link_is_repeated_a_few_times() {
        let (mut sim, _) = sim(FAST, 100, EXACT);
        sim.run(20_000, &mut changing(30, |now| now < 3_000));
        assert_eq!(sim.arrived(3_500, 20_000).count(), 8);
        assert_eq!(sim.arrived(5_500, 20_000).count(), 0);
    }

    /// The link is not measured by then, as the first frame was too small.
    #[test]
    fn first_large_change_after_a_tiny_first_frame_is_repeated() {
        let (mut sim, _) = scripted(M3, &[Call::Bytes(1_000), Call::Bytes(60_000)]);
        sim.run(7_000, &mut changing(30, |now| now == 0 || now == 3_000));
        assert!(sim.arrived(0, 4_000).count() == 2 && sim.arrived(4_000, 7_000).count() > 1);
    }

    /// A lost picture needs a keyframe, and then all bands again.
    #[test]
    fn keyframe_request_starts_the_bands_over() {
        let (mut sim, _) = sim(M3, 100, HARD_TO_SQUEEZE);
        let mut screen = changing(30, |now| now < 5_000);
        sim.run(7_500, &mut screen);
        let before = sim.arrivals.len();
        assert!(sim.arrived(6_000, 7_500).any(|a| a.keyframe), "sharpening has started");
        request_keyframe(&sim.keyframe_requested, &sim.link);
        sim.run(12_000, &mut screen);
        let after = &sim.arrivals[before..];
        let keyframe = after.iter().position(|a| a.keyframe).expect("a keyframe");
        assert!(after.len() > keyframe + 8 && after.iter().all(|a| a.size == (WIDTH, HEIGHT)));
    }

    /// Scrolls with openh264 for half a minute and checks the round trip a
    /// user sees.
    fn scroll_with_openh264(net: Net, over: u64) {
        let mut sim = Sim::new(net, 100, HIGH, openh264_factory());
        sim.run(30_000, &mut scrolling(1_600, |_| true));
        let rtts = sim.sorted_rtts(5_000, 30_000);
        let (median, p95) = (percentile(&rtts, 50), percentile(&rtts, 95));
        let sizes = sizes(&sim, 0, 30_000);
        println!("{net:?}: rtt {median}/{p95}/{} ms, {:.1} fps, {sizes:?}", rtts.last().unwrap(), sim.fps(5_000, 30_000));
        let trip = percentile(&sim.sorted_trips(5_000, 30_000), 50);
        assert!(median.max(trip) <= u64::from(net.rtt_ms) + over, "rtt {median}, trip {trip}");
        let late = percentile(&sim.sorted_trips(25_000, 30_000), 50);
        assert!(late <= u64::from(net.rtt_ms) + over, "data piles up: {late} ms at the end");
    }

    /// A page with a spot of 20x40 pixels that changes ten times a second from
    /// 5 to 15 seconds, and scrolls after that.
    fn typing_then_scrolling() -> Screen {
        let page = text_page_luma(WIDTH, HEIGHT, 0);
        let mut scroll = scrolling(1_600, |now| now >= 15_000);
        Box::new(move |now| {
            if now >= 15_000 {
                return scroll(now);
            }
            let typed = now >= 5_000 && now.is_multiple_of(100);
            if now != 0 && !typed {
                return None;
            }
            let mut luma = page.clone();
            for row in luma.chunks_mut(WIDTH as usize).skip(600).take(40) {
                row[300..320].fill(if now.is_multiple_of(200) { 0 } else { 235 });
            }
            Some(RawFrame { minor_change: typed, ..gray_frame(WIDTH, HEIGHT, luma) })
        })
    }

    /// The link is good again 15 seconds after the start; 10 seconds later
    /// scrolling has to be as smooth and sharp as if it always had been.
    fn check_recovered(sim: &mut Sim, screen: &mut Screen) {
        sim.run(15_000, screen);
        let (fps, sizes) = (sim.fps(25_000, 30_000), sizes(sim, 25_000, 30_000));
        println!("{fps:.1} fps, {sizes:?}, target {} kbps", target_kbps(sim));
        assert!(fps >= 24.0 && sizes == [(WIDTH, HEIGHT)], "{fps:.1} fps, {sizes:?}");
    }

    const GOOD: Net = Net { kbps: 30_000, rtt_ms: 30 };

    #[test]
    fn scrolling_recovers_after_typing_on_a_very_slow_link() {
        let (mut sim, mut screen) = (Sim::new(GOOD, 100, HIGH, openh264_factory()), typing_then_scrolling());
        sim.run(5_000, &mut screen);
        sim.set_net(Net { kbps: 200, rtt_ms: 300 });
        sim.run(10_000, &mut screen);
        sim.set_net(GOOD);
        check_recovered(&mut sim, &mut screen);
    }

    #[test]
    fn scrolling_recovers_after_typing_with_heavy_jitter() {
        let (mut sim, mut screen) = (Sim::new(GOOD, 100, HIGH, openh264_factory()), typing_then_scrolling());
        sim.run(5_000, &mut screen);
        sim.jitter_ms = 300;
        sim.run(10_000, &mut screen);
        sim.jitter_ms = 0;
        check_recovered(&mut sim, &mut screen);
    }

    /// TC-5: the same conditions as with the fake encoder above.
    #[test]
    fn scrolling_text_returns_to_the_preset_on_a_fast_link() {
        let mut fast = Sim::new(FAST, 100, HIGH, openh264_factory());
        fast.run(15_000, &mut scrolling(1_600, |_| true));
        let (fps, kbps) = (fast.fps(5_000, 15_000), fast.kbps(5_000, 15_000));

        let mut sim = Sim::new(M1, 100, HIGH, openh264_factory());
        let mut screen = scrolling(1_600, |_| true);
        sim.run(20_000, &mut screen);
        assert_eq!(sizes(&sim, 15_000, 20_000), [(1280, 720)]);
        sim.set_net(FAST);
        sim.run(10_000, &mut screen);
        for start in [30_000, 35_000] {
            sim.run(5_000, &mut screen);
            let (now_fps, now_kbps) = (sim.fps(start, start + 5_000), sim.kbps(start, start + 5_000));
            println!("{now_fps:.1} of {fps:.1} fps, {now_kbps:.0} of {kbps:.0} kbps, target {} kbps", target_kbps(&sim));
            assert!(now_fps >= 0.8 * fps && now_kbps >= 0.8 * kbps);
            // Text needs less than the preset, so the link is not measured up to its bitrate.
            let link = sim.link.lock();
            assert_eq!(link.frame_target(), link.preset_frame_bytes());
        }
        assert_eq!(sizes(&sim, 30_000, 40_000), [(WIDTH, HEIGHT)]);
    }

    #[test]
    fn scrolling_text_stays_responsive_when_the_link_slows_down() {
        let mut sim = Sim::new(FAST, 100, HIGH, openh264_factory());
        let mut screen = scrolling(1_600, |_| true);
        sim.run(20_000, &mut screen);
        sim.set_net(M3);
        sim.run(30_000, &mut screen);
        let (all, later) = (sim.sorted_rtts(20_000, 50_000), sim.sorted_rtts(23_000, 50_000));
        let trip = percentile(&sim.sorted_trips(23_000, 50_000), 50);
        let (median, p95) = (percentile(&later, 50), percentile(&later, 95));
        println!("{median}/{p95} ms, max {}, trip {trip}", all.last().unwrap());
        assert!(median.max(trip) <= 150 && p95 <= 250 && *all.last().unwrap() <= 2_000);
    }

    #[test]
    fn scrolling_text_keeps_the_preset_on_a_long_fast_path() {
        let mut sim = Sim::new(Net { kbps: 0, rtt_ms: 150 }, 100, HIGH, openh264_factory());
        let mut screen = scrolling(1_600, |_| true);
        for _ in 0..25 {
            sim.run(1_000, &mut screen);
            assert!(target_kbps(&sim) >= 16_588 * 8 / 10, "{} kbps", target_kbps(&sim));
        }
        assert_eq!(sizes(&sim, 0, 25_000), [(WIDTH, HEIGHT)]);
    }

    #[test]
    fn scrolling_text_stays_responsive_at_3_mbps() {
        scroll_with_openh264(M3, 100);
    }

    #[test]
    fn scrolling_text_stays_responsive_at_1_mbps() {
        scroll_with_openh264(M1, 150);
    }
}
