//! Encoder thread: waits for video room in the send queue, takes the latest
//! raw frame, encodes and queues it. Raw frames are dropped while the link is
//! slow; encoded frames never are, so the decoder never loses a reference.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sshr_proto::time::now_us;
use sshr_proto::{Message, SendQueue, VideoFrame};

use super::{EncoderFactory, FrameSlot, RawFrame, SlotWait, VideoEncoder};

/// A keyframe is forced at least this often.
pub const KEYFRAME_INTERVAL: Duration = Duration::from_secs(10);

/// How long one wait blocks before re-checking for shutdown.
const POLL: Duration = Duration::from_millis(200);

/// Minimum spacing between encodes when only a small area changed, so
/// spinners and blinking carets do not cost a full encode at the capture rate.
/// The first change after a quiet period is still encoded at once.
pub const MINOR_CHANGE_INTERVAL: Duration = Duration::from_millis(100);

/// Handle to the encoder thread.
pub struct EncoderHandle {
    slot: Arc<FrameSlot>,
    keyframe_requested: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl EncoderHandle {
    /// Makes the next encoded frame a keyframe.
    pub fn request_keyframe(&self) {
        self.keyframe_requested.store(true, Ordering::Relaxed);
    }

    /// Closes the slot and waits for the thread to exit.
    pub fn stop(&mut self) {
        self.slot.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for EncoderHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts the encoder thread. It ends when `slot` or `queue` closes.
pub fn spawn_encoder(slot: Arc<FrameSlot>, queue: SendQueue, fps: u32, factory: EncoderFactory) -> EncoderHandle {
    let keyframe_requested = Arc::new(AtomicBool::new(false));
    let mut state = EncodeLoop {
        slot: slot.clone(),
        queue,
        fps,
        retry_after: Duration::from_secs(1) / fps.max(1),
        factory,
        keyframe_requested: keyframe_requested.clone(),
        encoder: None,
        last_keyframe: None,
        last_encode: None,
        last_frame: None,
        last_skipped: false,
        seq: 0,
    };
    let thread = thread::Builder::new()
        .name("sshr-encoder".into())
        .spawn(move || state.run())
        .expect("spawn encoder thread");
    EncoderHandle { slot, keyframe_requested, thread: Some(thread) }
}

struct EncodeLoop {
    slot: Arc<FrameSlot>,
    queue: SendQueue,
    fps: u32,
    /// With no new frame for this long, a pending skip or keyframe is retried.
    retry_after: Duration,
    factory: EncoderFactory,
    keyframe_requested: Arc<AtomicBool>,
    /// Current encoder and the resolution it was built for.
    encoder: Option<(Box<dyn VideoEncoder>, u32, u32)>,
    last_keyframe: Option<Instant>,
    last_encode: Option<Instant>,
    /// Most recent frame handed to the encoder. Capture only delivers frames
    /// on change, so a static screen needs this to finish a skipped frame or
    /// to emit a keyframe.
    last_frame: Option<RawFrame>,
    /// The encoder produced no output for `last_frame`.
    last_skipped: bool,
    seq: u64,
}

impl EncodeLoop {
    fn run(&mut self) {
        tracing::debug!("encoder thread started");
        loop {
            match self.queue.wait_video_space(POLL) {
                Err(_) => break,
                // A stalled link keeps the video lane full; still honour `stop`.
                Ok(false) if self.slot.is_closed() => {
                    tracing::debug!("encoder stopped while the video lane was full");
                    break;
                }
                Ok(false) => continue,
                Ok(true) => {}
            }
            let frame = match self.slot.take_timeout(self.retry_after) {
                SlotWait::Frame(frame) => match self.hold_minor_change(frame) {
                    Some(frame) => frame,
                    None => break,
                },
                SlotWait::Timeout => match self.retry_frame() {
                    Some(frame) => frame,
                    None => continue,
                },
                SlotWait::Closed => break,
            };
            if !self.process(frame) {
                break;
            }
        }
        tracing::debug!(frames = self.seq, "encoder thread finished");
    }

    /// Delays a minor change until `MINOR_CHANGE_INTERVAL` after the previous
    /// encode. A frame arriving meanwhile replaces it, and ends the wait if it
    /// is a major change. None when the slot closes.
    fn hold_minor_change(&mut self, mut frame: RawFrame) -> Option<RawFrame> {
        let Some(last) = self.last_encode else { return Some(frame) };
        while frame.minor_change {
            let left = (last + MINOR_CHANGE_INTERVAL).saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.slot.take_timeout(left) {
                SlotWait::Frame(newer) => frame = newer,
                SlotWait::Timeout => break,
                SlotWait::Closed => return None,
            }
        }
        Some(frame)
    }

    /// The previous frame again, if it was skipped or a keyframe is pending.
    fn retry_frame(&mut self) -> Option<RawFrame> {
        if !self.last_skipped && !self.keyframe_pending() {
            return None;
        }
        let mut frame = self.last_frame.take()?;
        // The content is still what is on screen now.
        frame.capture_ts_us = now_us();
        Some(frame)
    }

    /// Encodes and queues one frame. Returns false when the thread should exit.
    fn process(&mut self, frame: RawFrame) -> bool {
        if !self.ensure_encoder(&frame) {
            return false;
        }
        let force = self.keyframe_pending();
        self.keyframe_requested.store(false, Ordering::Relaxed);
        let (encoder, _, _) = self.encoder.as_mut().expect("encoder just ensured");
        self.last_encode = Some(Instant::now());
        let result = encoder.encode(&frame, force);
        if force && !matches!(result, Ok(Some(ref e)) if e.keyframe) {
            // Keep the request pending until a keyframe is actually emitted.
            self.keyframe_requested.store(true, Ordering::Relaxed);
        }
        let keep_going = match result {
            Ok(Some(encoded)) => {
                self.last_skipped = false;
                self.send(&frame, encoded.data, encoded.keyframe)
            }
            Ok(None) => {
                self.last_skipped = true;
                true
            }
            Err(e) => {
                // Rebuilding restarts the stream with a keyframe on the next new
                // frame; the failing frame is not retried.
                tracing::warn!(error = %e, "encode failed, rebuilding encoder");
                self.encoder = None;
                self.last_skipped = false;
                return true;
            }
        };
        self.last_frame = Some(frame);
        keep_going
    }

    /// Makes sure an encoder matching the frame size exists, rebuilding it on
    /// resolution change. False if one cannot be created.
    fn ensure_encoder(&mut self, frame: &RawFrame) -> bool {
        let (w, h) = (frame.width, frame.height);
        if !matches!(self.encoder, Some((_, ew, eh)) if (ew, eh) == (w, h)) {
            match (self.factory)(w, h, self.fps) {
                Ok(enc) => {
                    tracing::info!(width = w, height = h, fps = self.fps, "encoder (re)built");
                    self.encoder = Some((enc, w, h));
                    self.last_keyframe = None;
                }
                Err(e) => {
                    tracing::error!(error = %e, width = w, height = h, "cannot create encoder, video stopped");
                    return false;
                }
            }
        }
        true
    }

    /// A keyframe was requested, or the periodic one is due.
    fn keyframe_pending(&self) -> bool {
        self.keyframe_requested.load(Ordering::Relaxed)
            || self.last_keyframe.is_none_or(|t| t.elapsed() >= KEYFRAME_INTERVAL)
    }

    fn send(&mut self, frame: &RawFrame, data: Vec<u8>, keyframe: bool) -> bool {
        if keyframe {
            self.last_keyframe = Some(Instant::now());
        }
        let msg = Message::VideoFrame(VideoFrame {
            seq: self.seq,
            capture_ts_us: frame.capture_ts_us,
            keyframe,
            width: frame.width,
            height: frame.height,
            data,
        });
        self.seq += 1;
        self.queue.send(msg).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::{EncodedFrame, PixelFormat};
    use anyhow::Result;
    use sshr_proto::send_queue;
    use std::sync::Mutex;

    /// Records (width, force) per call and echoes `force` as the keyframe flag.
    struct Recorder(Arc<Mutex<Vec<(u32, bool)>>>, u32);

    impl VideoEncoder for Recorder {
        fn encode(&mut self, _frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            self.0.lock().unwrap().push((self.1, force));
            Ok(Some(EncodedFrame { data: vec![0, 0, 0, 1], keyframe: force }))
        }
    }

    fn frame(w: u32) -> RawFrame {
        RawFrame::new(w, 2, PixelFormat::I420, vec![0; crate::video::yuv420_len(w, 2)], 7).unwrap()
    }

    fn next_video(rx: &sshr_proto::QueueReceiver) -> VideoFrame {
        match rx.recv() {
            Some(Message::VideoFrame(v)) => v,
            other => panic!("expected video, got {other:?}"),
        }
    }

    #[test]
    fn keyframes_on_start_and_resize() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let built = calls.clone();
        let factory: EncoderFactory = Box::new(move |w, _, _| Ok(Box::new(Recorder(built.clone(), w)) as _));
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let handle = spawn_encoder(slot.clone(), queue, 30, factory);

        slot.put(frame(4));
        let first = next_video(&rx);
        assert!(first.keyframe && first.seq == 0 && first.capture_ts_us == 7);
        slot.put(frame(4));
        assert!(!next_video(&rx).keyframe);
        slot.put(frame(8));
        let resized = next_video(&rx);
        assert!(resized.keyframe && resized.width == 8 && resized.seq == 2);
        drop(handle);
        assert_eq!(*calls.lock().unwrap(), vec![(4, true), (4, false), (8, true)]);
    }

    /// Echoes the frame's first byte; skips while `skip` is set.
    struct Scripted(Arc<AtomicBool>);

    impl VideoEncoder for Scripted {
        fn encode(&mut self, frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            if self.0.load(Ordering::SeqCst) {
                return Ok(None);
            }
            Ok(Some(EncodedFrame { data: vec![frame.data[0]], keyframe: force }))
        }
    }

    fn marked(mark: u8) -> RawFrame {
        let mut data = vec![0; crate::video::yuv420_len(4, 2)];
        data[0] = mark;
        RawFrame::new(4, 2, PixelFormat::I420, data, 0).unwrap()
    }

    fn minor(mark: u8) -> RawFrame {
        RawFrame { minor_change: true, ..marked(mark) }
    }

    #[test]
    fn minor_changes_are_spaced_but_major_ones_are_not() {
        let factory: EncoderFactory = Box::new(|_, _, _| Ok(Box::new(Scripted(Arc::default())) as _));
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let handle = spawn_encoder(slot.clone(), queue, 100, factory);

        slot.put(marked(1));
        assert_eq!(next_video(&rx).data, vec![1]);
        let start = Instant::now();
        slot.put(minor(2));
        std::thread::sleep(Duration::from_millis(20));
        // Replaces the held frame; only the newest minor change is sent.
        slot.put(minor(3));
        assert_eq!(next_video(&rx).data, vec![3]);
        assert!(start.elapsed() >= MINOR_CHANGE_INTERVAL - Duration::from_millis(5), "sent after {:?}", start.elapsed());

        let start = Instant::now();
        slot.put(minor(4));
        std::thread::sleep(Duration::from_millis(10));
        slot.put(marked(5));
        assert_eq!(next_video(&rx).data, vec![5]);
        assert!(start.elapsed() < MINOR_CHANGE_INTERVAL, "major change held for {:?}", start.elapsed());
        drop(handle);
    }

    #[test]
    fn stop_returns_while_video_lane_stays_full() {
        let factory: EncoderFactory = Box::new(|_, _, _| panic!("no frame should be encoded"));
        let slot = Arc::new(FrameSlot::new());
        let (queue, _rx) = send_queue();
        for seq in 0..sshr_proto::VIDEO_QUEUE_CAPACITY as u64 {
            let frame = VideoFrame { seq, capture_ts_us: 0, keyframe: false, width: 2, height: 2, data: vec![0] };
            queue.try_send(Message::VideoFrame(frame)).unwrap();
        }
        let mut handle = spawn_encoder(slot, queue.clone(), 30, factory);
        std::thread::sleep(POLL / 2);
        let start = Instant::now();
        handle.stop();
        assert!(start.elapsed() < POLL * 3, "stop took {:?}", start.elapsed());
        assert!(!queue.is_closed());
    }

    #[test]
    fn static_screen_finishes_skipped_frame_and_serves_keyframe_requests() {
        let skip = Arc::new(AtomicBool::new(false));
        let enc_skip = skip.clone();
        let factory: EncoderFactory = Box::new(move |_, _, _| Ok(Box::new(Scripted(enc_skip.clone())) as _));
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let handle = spawn_encoder(slot.clone(), queue, 100, factory);

        slot.put(marked(1));
        assert_eq!(next_video(&rx).data, vec![1]);
        // The last change is skipped by rate control and capture then goes quiet.
        skip.store(true, Ordering::SeqCst);
        slot.put(marked(2));
        std::thread::sleep(Duration::from_millis(50));
        skip.store(false, Ordering::SeqCst);
        let retried = next_video(&rx);
        assert_eq!(retried.data, vec![2]);
        assert!(!retried.keyframe);
        assert!(rx.try_recv().is_none(), "nothing more to send on a static screen");

        handle.request_keyframe();
        let key = next_video(&rx);
        assert!(key.keyframe);
        assert_eq!(key.data, vec![2]);
    }
}
