//! Encoder thread: waits for video room in the send queue, lets `Stream`
//! encode the latest raw frame and queues the result. Raw frames are dropped
//! while the link is slow; encoded frames never are, so the decoder never
//! loses a reference.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sshr_proto::{Message, SendQueue, VideoFrame};

use super::link::LinkControl;
use super::stream::{request_keyframe, Output, Step, Stream, StreamSettings, POLL};
use super::{EncoderFactory, FrameSlot, SlotWait};

/// Handle to the encoder thread.
pub struct EncoderHandle {
    slot: Arc<FrameSlot>,
    link: LinkControl,
    keyframe_requested: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl EncoderHandle {
    /// Makes the next encoded frame a keyframe.
    pub fn request_keyframe(&self) {
        request_keyframe(&self.keyframe_requested, &self.link);
        self.slot.wake();
    }

    /// Lets the thread look at the changed state of the link.
    pub fn wake(&self) {
        self.slot.wake();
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
pub fn spawn_encoder(
    slot: Arc<FrameSlot>,
    queue: SendQueue,
    settings: StreamSettings,
    link: LinkControl,
    factory: EncoderFactory,
) -> EncoderHandle {
    let keyframe_requested = Arc::new(AtomicBool::new(false));
    let stream = Stream::new(settings, factory, link.clone(), keyframe_requested.clone());
    let encode_loop = EncodeLoop { slot: slot.clone(), queue, link: link.clone(), stream };
    let thread = thread::Builder::new()
        .name("sshr-encoder".into())
        .spawn(move || encode_loop.run())
        .expect("spawn encoder thread");
    EncoderHandle { slot, link, keyframe_requested, thread: Some(thread) }
}

struct EncodeLoop {
    slot: Arc<FrameSlot>,
    queue: SendQueue,
    link: LinkControl,
    stream: Stream,
}

impl EncodeLoop {
    fn run(mut self) {
        tracing::debug!("encoder thread started");
        let mut wait = Duration::ZERO;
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
            match self.slot.take_timeout(wait) {
                SlotWait::Frame(frame) => self.stream.offer(frame, Instant::now()),
                SlotWait::Timeout => {}
                SlotWait::Closed => break,
            }
            wait = match self.stream.step(Instant::now()) {
                Step::Wait(time) => time,
                Step::Failed => break,
                Step::Send(output) => {
                    if !self.send(output) {
                        break;
                    }
                    Duration::ZERO
                }
            };
        }
        tracing::debug!("encoder thread finished");
    }

    /// Queues one frame. False when the queue is closed.
    fn send(&self, output: Output) -> bool {
        let Output { capture_ts_us, width, height, encoded } = output;
        let seq = self.link.lock().on_sent(encoded.data.len(), encoded.keyframe, Instant::now());
        let frame = VideoFrame { seq, capture_ts_us, keyframe: encoded.keyframe, width, height, data: encoded.data };
        self.queue.send(Message::VideoFrame(frame)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::stream::MINOR_CHANGE_INTERVAL;
    use crate::video::{target_bitrate, EncodedFrame, EncoderSettings, PixelFormat, RawFrame, VideoEncoder};
    use anyhow::Result;
    use sshr_proto::send_queue;
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;

    fn settings(fps: u32) -> StreamSettings {
        StreamSettings { fps, bits_per_pixel: 0.1 }
    }

    /// Link to a client that does not acknowledge frames.
    fn legacy() -> LinkControl {
        let link = LinkControl::new(Instant::now());
        link.lock().on_other_message();
        link
    }

    /// Records (width, force) per call and echoes `force` as the keyframe flag.
    struct Recorder(Arc<Mutex<Vec<(u32, bool)>>>, EncoderSettings);

    impl VideoEncoder for Recorder {
        fn encode(&mut self, _frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            self.0.lock().unwrap().push((self.1.width, force));
            Ok(Some(EncodedFrame { data: vec![0, 0, 0, 1], keyframe: force }))
        }

        fn set_bitrate(&mut self, _bps: u32) -> Result<()> {
            Ok(())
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
        let factory: EncoderFactory = Box::new(move |settings| {
            assert_eq!(settings.bitrate, target_bitrate(settings.width, 2, 30, 0.1));
            Ok(Box::new(Recorder(built.clone(), settings)))
        });
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let handle = spawn_encoder(slot.clone(), queue, settings(30), legacy(), factory);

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

        fn set_bitrate(&mut self, _bps: u32) -> Result<()> {
            Ok(())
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
        let factory: EncoderFactory = Box::new(|_| Ok(Box::new(Scripted(Arc::default())) as _));
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let handle = spawn_encoder(slot.clone(), queue, settings(100), legacy(), factory);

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

    /// `Scripted` that takes minor changes at the capture rate.
    struct Unpaced(Scripted);

    impl VideoEncoder for Unpaced {
        fn encode(&mut self, frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            self.0.encode(frame, force)
        }

        fn set_bitrate(&mut self, bps: u32) -> Result<()> {
            self.0.set_bitrate(bps)
        }

        fn paces_minor_changes(&self) -> bool {
            false
        }
    }

    #[test]
    fn unpaced_encoder_gets_every_minor_change_at_once() {
        let factory: EncoderFactory = Box::new(|_| Ok(Box::new(Unpaced(Scripted(Arc::default()))) as _));
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let handle = spawn_encoder(slot.clone(), queue, settings(100), legacy(), factory);

        slot.put(marked(1));
        assert_eq!(next_video(&rx).data, vec![1]);
        let start = Instant::now();
        for mark in 2..=6 {
            slot.put(minor(mark));
            assert_eq!(next_video(&rx).data, vec![mark]);
        }
        assert!(start.elapsed() < MINOR_CHANGE_INTERVAL, "five minor changes took {:?}", start.elapsed());
        drop(handle);
    }

    #[test]
    fn stop_returns_while_video_lane_stays_full() {
        let factory: EncoderFactory = Box::new(|_| panic!("no frame should be encoded"));
        let slot = Arc::new(FrameSlot::new());
        let (queue, _rx) = send_queue();
        for seq in 0..sshr_proto::VIDEO_QUEUE_CAPACITY as u64 {
            let frame = VideoFrame { seq, capture_ts_us: 0, keyframe: false, width: 2, height: 2, data: vec![0] };
            queue.try_send(Message::VideoFrame(frame)).unwrap();
        }
        let mut handle = spawn_encoder(slot, queue.clone(), settings(30), legacy(), factory);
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
        let factory: EncoderFactory = Box::new(move |_| Ok(Box::new(Scripted(enc_skip.clone())) as _));
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let handle = spawn_encoder(slot.clone(), queue, settings(100), legacy(), factory);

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

    /// Outputs the frame's first byte, repeated to the length in the second field.
    struct Sized(Arc<Mutex<Vec<u8>>>, usize);

    impl VideoEncoder for Sized {
        fn encode(&mut self, frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            self.0.lock().unwrap().push(frame.data[0]);
            Ok(Some(EncodedFrame { data: vec![frame.data[0]; self.1], keyframe: force }))
        }

        fn set_bitrate(&mut self, _bps: u32) -> Result<()> {
            Ok(())
        }
    }

    /// Link measured at 3 Mbps and 50 ms with one frame, number 0.
    fn measured() -> LinkControl {
        let start = Instant::now() - Duration::from_secs(1);
        let at = |ms| start + Duration::from_millis(ms);
        let link = LinkControl::new(at(0));
        let mut state = link.lock();
        state.on_ack(0, at(50));
        state.on_sent(37_500, true, at(50));
        state.on_ack(1, at(200));
        assert!(state.take_ping(1, at(200)));
        state.on_pong(1, at(250));
        assert!(state.bandwidth().is_some_and(|bps| (2.8e6..3.2e6).contains(&bps)), "{:?}", state.bandwidth());
        drop(state);
        link
    }

    /// Everything that is sent before nothing comes for a while.
    fn sent_until_quiet(rx: &sshr_proto::QueueReceiver) -> Vec<VideoFrame> {
        let (mut sent, mut last) = (Vec::new(), Instant::now());
        while last.elapsed() < Duration::from_millis(150) {
            match rx.try_recv() {
                Some(Message::VideoFrame(frame)) => {
                    sent.push(frame);
                    last = Instant::now();
                }
                Some(other) => panic!("unexpected {other:?}"),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        sent
    }

    /// TC-1: several frames may be on their way, up to the limit.
    #[test]
    fn stops_encoding_at_the_limit_and_goes_on_with_the_newest_picture() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let log = calls.clone();
        let factory: EncoderFactory = Box::new(move |_| Ok(Box::new(Sized(log.clone(), 1_000)) as _));
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let link = measured();
        let handle = spawn_encoder(slot.clone(), queue, settings(100), link.clone(), factory);

        let mut sent = Vec::new();
        let mut mark = 0;
        loop {
            mark += 1;
            slot.put(marked(mark));
            let new = sent_until_quiet(&rx);
            if new.is_empty() {
                break;
            }
            sent.extend(new);
            assert!(mark < 50, "no limit");
        }
        assert!(sent.len() >= 2, "only {} frames at once", sent.len());
        let encoded = calls.lock().unwrap().len();
        for _ in 0..5 {
            mark += 1;
            slot.put(marked(mark));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(sent_until_quiet(&rx).is_empty());
        assert_eq!(calls.lock().unwrap().len(), encoded, "nothing is encoded while the link is full");

        link.lock().on_ack(sent.last().unwrap().seq + 1, Instant::now());
        handle.wake();
        sent.extend(sent_until_quiet(&rx));
        assert_eq!(sent.last().unwrap().data[0], mark, "the newest picture");
        let marks: Vec<u8> = sent.iter().map(|f| f.data[0]).collect();
        assert_eq!(marks, *calls.lock().unwrap(), "every encoded frame is sent, in order");
        assert!(sent.iter().zip(1..).all(|(f, seq)| f.seq == seq));
    }

    /// TC-2: a frame far above the limit leaves on an idle link and holds the next one back.
    #[test]
    fn a_frame_above_the_limit_is_sent_on_an_idle_link() {
        let factory: EncoderFactory = Box::new(|_| Ok(Box::new(Sized(Arc::default(), 400_000)) as _));
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let link = measured();
        let handle = spawn_encoder(slot.clone(), queue, settings(100), link.clone(), factory);

        slot.put(marked(1));
        let first = next_video(&rx);
        assert_eq!((first.data.len(), first.data[0]), (400_000, 1));
        slot.put(marked(2));
        assert!(sent_until_quiet(&rx).is_empty(), "not before the big one is confirmed");
        link.lock().on_ack(first.seq + 1, Instant::now());
        handle.wake();
        assert_eq!(next_video(&rx).data[0], 2);
    }

    #[test]
    fn waits_for_acks_and_then_encodes_the_newest_picture() {
        let factory: EncoderFactory = Box::new(|_| Ok(Box::new(Scripted(Arc::default())) as _));
        let slot = Arc::new(FrameSlot::new());
        let (queue, rx) = send_queue();
        let link = LinkControl::new(Instant::now());
        link.lock().on_ack(0, Instant::now());
        let handle = spawn_encoder(slot.clone(), queue, settings(100), link.clone(), factory);

        slot.put(marked(1));
        assert_eq!(next_video(&rx).data, vec![1]);
        for mark in 2..=4 {
            slot.put(marked(mark));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(rx.try_recv().is_none(), "nothing may follow the unconfirmed frame");
        let start = Instant::now();
        link.lock().on_ack(1, Instant::now());
        handle.wake();
        let next = next_video(&rx);
        assert_eq!((next.seq, next.data), (1, vec![4]));
        assert!(start.elapsed() < POLL, "woken by the acknowledgement");
        // The client never answers again; stopping still works.
        slot.put(marked(5));
        let start = Instant::now();
        drop(handle);
        assert!(start.elapsed() < POLL * 2);
    }
}
