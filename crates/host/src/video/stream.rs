//! Decides what to encode next and when: new pictures, retries of skipped
//! ones and keyframes, as the link and the encoder allow. It owns the encoder
//! but no thread and no clock; `pipeline.rs` drives it.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sshr_proto::time::now_us;

use super::link::{Ceiling, LinkControl, Mode};
use super::refine::{repeat_target, sharp_rows, Conditions, Refiner, Task};
use super::scale::{Blur, Scaler};
use super::size::{scaled_size, Demand};
use super::{target_bitrate, EncodedFrame, EncoderFactory, EncoderSettings, RawFrame, VideoEncoder};

/// Without flow control a keyframe is forced at least this often.
const KEYFRAME_INTERVAL: Duration = Duration::from_secs(10);

/// Longest wait for something that is announced by a wake-up.
pub(super) const POLL: Duration = Duration::from_millis(200);

/// Minimum spacing between encodes when only a small area changed and the
/// encoder asks for it (`VideoEncoder::paces_minor_changes`), so
/// spinners and blinking carets do not cost a full encode at the capture rate.
/// The first change after a quiet period is still encoded at once.
pub(super) const MINOR_CHANGE_INTERVAL: Duration = Duration::from_millis(100);

/// The bitrate is adjusted only when the frame target moved by more than this share.
const BITRATE_STEP: f64 = 0.1;

/// A still picture is encoded again this long after a failure, a few times.
const FAILURE_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRIES: u32 = 3;

/// A large change that used this share of its target may lack detail.
const SQUEEZED: f64 = 0.5;

/// Picture settings of one stream.
#[derive(Debug, Clone, Copy)]
pub struct StreamSettings {
    pub fps: u32,
    /// Upper bound of the bitrate, per pixel per frame.
    pub bits_per_pixel: f64,
}

/// One encoded picture, ready to be sent.
pub(super) struct Output {
    pub capture_ts_us: u64,
    pub width: u32,
    pub height: u32,
    pub encoded: EncodedFrame,
}

pub(super) enum Step {
    Send(Output),
    /// Nothing to do until a new picture, an acknowledgement, a keyframe
    /// request, or this much time.
    Wait(Duration),
    /// No encoder can be created.
    Failed,
}

/// Asks for a keyframe, unless one is already on its way: on a slow link the
/// client asks again before it arrives.
pub(super) fn request_keyframe(requested: &AtomicBool, link: &LinkControl) {
    if link.lock().keyframe_in_flight() {
        tracing::debug!("keyframe already on its way, request ignored");
        return;
    }
    requested.store(true, Ordering::Relaxed);
}

/// The current encoder and what it was last set to.
struct Running {
    encoder: Box<dyn VideoEncoder>,
    width: u32,
    height: u32,
    frame_target: u32,
    bitrate_error_logged: bool,
}

pub(super) struct Stream {
    settings: StreamSettings,
    factory: EncoderFactory,
    link: LinkControl,
    keyframe_requested: Arc<AtomicBool>,
    running: Option<Running>,
    /// Newest picture not encoded yet.
    pending: Option<RawFrame>,
    /// Most recent frame handed to the encoder. Capture only delivers frames
    /// on change, so a static screen needs this to finish a skipped frame or
    /// to emit a keyframe.
    last_frame: Option<RawFrame>,
    /// Encoder failures since the last success.
    failures: u32,
    /// The encoder produced no output for `last_frame`.
    last_skipped: bool,
    last_encode: Option<Instant>,
    last_keyframe: Option<Instant>,
    /// Size of the last frame relative to its target if it was a large change, or 0.
    last_ratio: f64,
    /// Large changes come faster than the link takes them.
    continuous: bool,
    /// Makes smaller pictures for slow links.
    shrink: Option<Scaler>,
    refiner: Refiner,
    /// Makes blurred pictures for `refiner`.
    blur: Option<Blur>,
}

/// How to encode the next picture.
struct Plan {
    size: (u32, u32),
    keyframe: bool,
    task: Option<Task>,
}

impl Stream {
    pub fn new(settings: StreamSettings, factory: EncoderFactory, link: LinkControl, keyframe_requested: Arc<AtomicBool>) -> Self {
        Stream {
            settings,
            factory,
            link,
            keyframe_requested,
            running: None,
            pending: None,
            last_frame: None,
            failures: 0,
            last_skipped: false,
            last_encode: None,
            last_keyframe: None,
            last_ratio: 0.0,
            continuous: false,
            shrink: None,
            refiner: Refiner::new(),
            blur: None,
        }
    }

    /// Takes a new picture, replacing one that is still waiting.
    pub fn offer(&mut self, mut frame: RawFrame, now: Instant) {
        if !frame.minor_change {
            self.refiner.on_large_change(now);
        }
        if let Some(old) = &self.pending {
            // Also when they wait for a frame sent to sharpen the picture.
            self.continuous |= !frame.minor_change && !old.minor_change;
            frame.replace(old);
        }
        self.pending = Some(frame);
    }

    /// Encodes the next picture if there is one and the link allows it.
    pub fn step(&mut self, now: Instant) -> Step {
        let Some(full) = self.pending.as_ref().or(self.last_frame.as_ref()).map(|f| (f.width, f.height)) else {
            return Step::Wait(POLL);
        };
        self.update_ceiling(full);
        let task = self.refine_task(full, now);
        let wait = self.time_until_due(task, now);
        if !wait.is_zero() {
            return Step::Wait(wait);
        }
        let size = if task.is_some() { full } else { self.output_size(full, now) };
        let blurred = matches!(task, Some(Task::Blurred { .. }));
        let keyframe = blurred || self.keyframe_due(now) || !self.runs_at(size);
        // Bands are big, so they go one at a time to stay interruptible.
        let alone = keyframe || matches!(task, Some(Task::Bands { .. }));
        if !self.link.lock().permits(alone, now) {
            self.continuous |= self.last_ratio > 0.0 && self.large_change_pending();
            return Step::Wait(POLL);
        }
        let Some(frame) = self.take_frame() else { return Step::Wait(POLL) };
        self.encode(frame, Plan { size, keyframe, task }, now)
    }

    fn large_change_pending(&self) -> bool {
        self.pending.as_ref().is_some_and(|f| !f.minor_change)
    }

    /// What to do to sharpen the picture, if the screen is quiet.
    fn refine_task(&mut self, full: (u32, u32), now: Instant) -> Option<Task> {
        if self.large_change_pending() {
            return None;
        }
        let conditions = {
            let mut link = self.link.lock();
            if link.mode(now) != Mode::Active {
                return None;
            }
            Conditions {
                level: link.size.level(),
                pixels: full.0 * full.1,
                bandwidth: link.bandwidth()?,
                at_preset: link.frame_target() == link.preset_frame_bytes(),
            }
        };
        if self.keyframe_due(now) {
            self.refiner.restart();
        }
        self.refiner.task(conditions, now)
    }

    /// How long until the next picture is due: `task`, the waiting picture or
    /// a retry of the last one. At most `POLL`.
    fn time_until_due(&self, task: Option<Task>, now: Instant) -> Duration {
        let after_last = |spacing| self.last_encode.map_or(Duration::ZERO, |t| (t + spacing).saturating_duration_since(now));
        let retry = after_last(Duration::from_secs(1) / self.settings.fps.max(1));
        if self.pending.is_none() && self.running.is_none() {
            return if self.failures <= MAX_RETRIES { after_last(FAILURE_RETRY) } else { POLL };
        }
        if task.is_some() {
            let settling = matches!(task, Some(Task::Settle { .. }));
            return if self.last_skipped && !settling { retry } else { Duration::ZERO };
        }
        if let Some(frame) = &self.pending {
            let paced = self.running.as_ref().is_none_or(|r| r.encoder.paces_minor_changes());
            return if frame.minor_change && paced { after_last(MINOR_CHANGE_INTERVAL) } else { Duration::ZERO };
        }
        if self.last_skipped {
            return retry;
        }
        if self.keyframe_due(now) {
            return Duration::ZERO;
        }
        let refine = self.refiner.wait(self.link.lock().size.level(), now);
        // Without a task it cannot be due now.
        refine.filter(|wait| !wait.is_zero()).unwrap_or(POLL).min(POLL)
    }

    /// The waiting picture, or the last one again.
    fn take_frame(&mut self) -> Option<RawFrame> {
        self.pending.take().or_else(|| {
            let mut frame = self.last_frame.take()?;
            // The content is still what is on screen now.
            frame.capture_ts_us = now_us();
            Some(frame)
        })
    }

    fn update_ceiling(&self, (width, height): (u32, u32)) {
        let StreamSettings { fps, bits_per_pixel } = self.settings;
        let bitrate = target_bitrate(width, height, fps, bits_per_pixel);
        self.link.lock().set_ceiling(Ceiling { bitrate, fps });
    }

    /// Size to encode the next picture at. Only large changes change it.
    fn output_size(&self, full: (u32, u32), now: Instant) -> (u32, u32) {
        let mut link = self.link.lock();
        if self.large_change_pending() {
            let (target, preset) = (link.frame_target(), link.preset_frame_bytes());
            let demand = Demand { full, target, preset, continuous: self.continuous, last_ratio: self.last_ratio };
            link.size.choose(demand, now);
        }
        scaled_size(full, link.size.level())
    }

    /// The picture at `size`; None if it cannot be scaled.
    fn shrunk(&mut self, frame: &RawFrame, size: (u32, u32)) -> Option<RawFrame> {
        let mut scaler = self.shrink.take().filter(|s| s.size() == size).unwrap_or_else(|| Scaler::new(size));
        match scaler.scale(frame) {
            Ok(scaled) => {
                self.shrink = Some(scaler);
                Some(scaled)
            }
            Err(e) => {
                self.scaling_failed(&e);
                None
            }
        }
    }

    fn scaling_failed(&mut self, error: &anyhow::Error) {
        tracing::warn!(error = format!("{error:#}"), "cannot scale pictures, keeping the full size");
        self.link.lock().size.disable();
        self.refiner.give_up_bands();
    }

    fn runs_at(&self, size: (u32, u32)) -> bool {
        self.running.as_ref().is_some_and(|r| (r.width, r.height) == size)
    }

    /// A keyframe was requested, the encoder has not produced its first one,
    /// or, without flow control, the periodic one is due.
    fn keyframe_due(&self, now: Instant) -> bool {
        let Some(last) = self.last_keyframe else { return true };
        self.keyframe_requested.load(Ordering::Relaxed)
            || (self.link.lock().mode(now) == Mode::Legacy && now.saturating_duration_since(last) >= KEYFRAME_INTERVAL)
    }

    /// `frame` as `plan` wants it; None if it cannot be scaled.
    fn prepare<'a>(&mut self, frame: &'a RawFrame, plan: &Plan) -> Option<Cow<'a, RawFrame>> {
        let full = (frame.width, frame.height);
        let (level, sharp) = match plan.task {
            Some(Task::Blurred { level }) => (level, 0),
            Some(Task::Bands { level, sharp } | Task::Settle { level, sharp }) => (level, sharp),
            _ if plan.size == full => return Some(Cow::Borrowed(frame)),
            _ => return self.shrunk(frame, plan.size).map(Cow::Owned),
        };
        let sizes = (full, scaled_size(full, level));
        let mut blur = self.blur.take().filter(|b| b.sizes() == sizes).unwrap_or_else(|| Blur::new(sizes.0, sizes.1));
        match blur.apply(frame, sharp_rows(full.1, sharp)) {
            Ok(blurred) => {
                self.blur = Some(blur);
                Some(Cow::Owned(blurred))
            }
            Err(e) => {
                self.scaling_failed(&e);
                None
            }
        }
    }

    fn encode(&mut self, frame: RawFrame, plan: Plan, now: Instant) -> Step {
        let Some(input) = self.prepare(&frame, &plan) else {
            self.pending = Some(frame);
            return Step::Wait(Duration::ZERO);
        };
        let target = self.frame_target(plan.task);
        if !self.ensure_encoder(plan.size, target) {
            return Step::Failed;
        }
        let Some(encoded) = self.run_encoder(&input, plan.keyframe, now) else {
            drop(input);
            // The screen may not change again, and may be blurred on the client.
            self.last_frame = Some(frame);
            return Step::Wait(POLL);
        };
        drop(input);
        self.failures = 0;
        self.last_skipped = encoded.is_none();
        let (capture_ts_us, minor) = (frame.capture_ts_us, frame.minor_change);
        self.last_frame = Some(frame);
        if plan.task.is_some() {
            self.link.lock().size.reset();
            let settle = self.running.as_ref().map_or(0, |r| r.encoder.settle_frames());
            self.refiner.on_output(encoded.as_ref().map(|e| e.data.len()), target, settle, now);
            self.last_ratio = 0.0;
        }
        let Some(encoded) = encoded else { return Step::Wait(Duration::ZERO) };
        if encoded.keyframe {
            self.last_keyframe = Some(now);
        }
        if plan.task.is_none() {
            self.note_size(&encoded, minor, now);
        }
        Step::Send(Output { capture_ts_us, width: plan.size.0, height: plan.size.1, encoded })
    }

    /// Frame size to encode at, in bytes.
    fn frame_target(&self, task: Option<Task>) -> u32 {
        let link = self.link.lock();
        match task {
            None | Some(Task::Blurred { .. }) => link.frame_target(),
            // The bands limit the size of these frames.
            Some(Task::Bands { .. } | Task::Settle { .. }) => link.preset_frame_bytes(),
            Some(Task::Repeat) => {
                let target = link.bandwidth().map_or(0, |bps| repeat_target(bps, link.preset_frame_bytes()));
                target.max(link.frame_target())
            }
        }
    }

    /// Output of the current encoder; None if it failed and was dropped.
    fn run_encoder(&mut self, frame: &RawFrame, force: bool, now: Instant) -> Option<Option<EncodedFrame>> {
        self.keyframe_requested.store(false, Ordering::Relaxed);
        self.last_encode = Some(now);
        let running = self.running.as_mut().expect("encoder just ensured");
        let result = running.encoder.encode(frame, force);
        if matches!(result, Ok(Some(ref e)) if e.keyframe) {
            // Also answers requests that came while it was being encoded.
            self.keyframe_requested.store(false, Ordering::Relaxed);
        } else if force {
            // Keep the request pending until a keyframe is actually emitted.
            self.keyframe_requested.store(true, Ordering::Relaxed);
        }
        self.link.lock().log_change((frame.width, frame.height), now);
        result
            .inspect_err(|e| {
                tracing::warn!(error = %e, "encode failed, rebuilding encoder");
                self.running = None;
                self.failures += 1;
                self.last_skipped = false;
                self.refiner.cancel();
            })
            .ok()
    }

    /// Remembers how well a large change met its target, and whether the
    /// target limited the picture.
    fn note_size(&mut self, encoded: &EncodedFrame, minor: bool, now: Instant) {
        let target = self.running.as_ref().map_or(1, |r| r.frame_target);
        let ratio = encoded.data.len() as f64 / f64::from(target.max(1));
        // The first keyframe of a connection is not limited by the link.
        let limited = if encoded.keyframe { self.link.lock().bandwidth().is_some() } else { !minor };
        if limited && ratio >= SQUEEZED {
            self.refiner.on_squeezed(encoded.keyframe, now);
        }
        self.continuous &= minor;
        self.last_ratio = match (minor, encoded.keyframe) {
            (true, _) => 0.0,
            // Keyframes are big whatever the target is, so they say nothing.
            (false, true) => 1.0,
            (false, false) => ratio,
        };
    }

    /// Makes sure an encoder of this size exists and follows `frame_target`.
    /// False if none can be created.
    fn ensure_encoder(&mut self, (width, height): (u32, u32), frame_target: u32) -> bool {
        let (preset, bitrate, max_bitrate) = {
            let link = self.link.lock();
            let preset = link.preset_frame_bytes();
            (preset, link.encoder_bitrate(frame_target), link.encoder_bitrate(preset))
        };
        let fps = self.settings.fps;
        if self.runs_at((width, height)) {
            self.running.as_mut().expect("encoder runs").follow(frame_target, preset, bitrate);
            return true;
        }
        match (self.factory)(EncoderSettings { width, height, fps, bitrate, max_bitrate }) {
            Ok(encoder) => {
                tracing::info!(width, height, fps, bitrate, "encoder (re)built");
                self.running = Some(Running { encoder, width, height, frame_target, bitrate_error_logged: false });
                self.last_keyframe = None;
                true
            }
            Err(e) => {
                tracing::error!(error = %e, width, height, "cannot create encoder, video stopped");
                false
            }
        }
    }
}

impl Running {
    /// Passes a noticeably changed frame target on to the encoder.
    fn follow(&mut self, frame_target: u32, preset: u32, bitrate: u32) {
        let change = (f64::from(frame_target) / f64::from(self.frame_target.max(1)) - 1.0).abs();
        let back_to_preset = frame_target == preset && self.frame_target != preset;
        if change <= BITRATE_STEP && !back_to_preset {
            return;
        }
        self.frame_target = frame_target;
        if let Err(e) = self.encoder.set_bitrate(bitrate) {
            if !std::mem::replace(&mut self.bitrate_error_logged, true) {
                tracing::warn!(error = %e, bitrate, "encoder keeps its bitrate");
            }
        }
    }
}
