//! H.264 decoding thread and the latest-frame slot shared with the renderer.

use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use openh264::decoder::{DecodedYUV, Decoder};
use openh264::formats::YUVSource;
use sshr_proto::{Message, SendQueue, VideoFrame};

/// One decoded picture in I420 layout. Planes keep the decoder's row stride.
pub struct I420Frame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub y_stride: u32,
    pub uv_stride: u32,
}

impl I420Frame {
    pub fn chroma_size(&self) -> (u32, u32) {
        (self.width.div_ceil(2), self.height.div_ceil(2))
    }

    fn from_decoded(seq: u64, yuv: &DecodedYUV<'_>) -> Self {
        let (w, h) = yuv.dimensions();
        let (y_stride, uv_stride, _) = yuv.strides();
        let uv_rows = h.div_ceil(2);
        let plane = |data: &[u8], stride: usize, rows: usize| data[..(stride * rows).min(data.len())].to_vec();
        I420Frame {
            seq,
            width: w as u32,
            height: h as u32,
            y: plane(yuv.y(), y_stride, h),
            u: plane(yuv.u(), uv_stride, uv_rows),
            v: plane(yuv.v(), uv_stride, uv_rows),
            y_stride: y_stride as u32,
            uv_stride: uv_stride as u32,
        }
    }
}

/// Holds only the newest decoded frame; a newer one replaces an unrendered older one.
#[derive(Default)]
pub struct FrameSlot {
    latest: Mutex<Option<I420Frame>>,
}

impl FrameSlot {
    pub fn store(&self, frame: I420Frame) {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(frame);
    }

    pub fn take(&self) -> Option<I420Frame> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// How often a keyframe request is repeated while still waiting for one.
const KEYFRAME_RETRY: Duration = Duration::from_secs(1);

/// After a gap in the stream (decode error or dropped frames) P-frames would
/// decode into garbage, so frames are skipped until the next keyframe.
#[derive(Debug, Default)]
pub struct KeyframeGate {
    waiting: bool,
    last_request: Option<Instant>,
}

impl KeyframeGate {
    /// Marks the stream as broken; following non-keyframes are rejected.
    pub fn broken(&mut self) {
        self.waiting = true;
    }

    /// Whether a frame may pass. A keyframe clears the waiting state.
    pub fn admit(&mut self, keyframe: bool) -> bool {
        if keyframe {
            self.waiting = false;
            self.last_request = None;
        }
        !self.waiting
    }

    /// True if a `RequestKeyframe` should be sent now (first time, then at most once per retry interval).
    pub fn should_request(&mut self, now: Instant) -> bool {
        if !self.waiting {
            return false;
        }
        match self.last_request {
            Some(t) if now.duration_since(t) < KEYFRAME_RETRY => false,
            _ => {
                self.last_request = Some(now);
                true
            }
        }
    }

    /// Requests a keyframe through `queue` if due.
    pub fn request_if_due(&mut self, queue: &SendQueue, why: &str) {
        if self.should_request(Instant::now()) {
            tracing::info!(reason = why, "requesting keyframe");
            let _ = queue.send(Message::RequestKeyframe);
        }
    }
}

/// Starts the decoder thread. It runs until `frames` disconnects and calls
/// `on_frame` after each decoded picture is stored in `slot`.
pub fn spawn_decoder<F>(frames: Receiver<VideoFrame>, slot: Arc<FrameSlot>, queue: SendQueue, on_frame: F) -> JoinHandle<()>
where
    F: Fn(u64) + Send + 'static,
{
    thread::Builder::new()
        .name("sshr-decoder".into())
        .spawn(move || match Decoder::new() {
            Ok(decoder) => decode_loop(decoder, &frames, &slot, &queue, on_frame),
            Err(e) => tracing::error!(error = %e, "cannot create H.264 decoder"),
        })
        .expect("spawn decoder thread")
}

/// Decodes every frame that passes the gate; the slot keeps only the newest result.
fn decode_loop<F: Fn(u64)>(mut decoder: Decoder, frames: &Receiver<VideoFrame>, slot: &FrameSlot, queue: &SendQueue, on_frame: F) {
    let mut gate = KeyframeGate::default();
    for frame in frames {
        if !gate.admit(frame.keyframe) {
            tracing::debug!(seq = frame.seq, "skipping frame until keyframe");
            gate.request_if_due(queue, "decoder waiting for keyframe");
            continue;
        }
        match decoder.decode(&frame.data) {
            Ok(Some(yuv)) => {
                slot.store(I420Frame::from_decoded(frame.seq, &yuv));
                on_frame(frame.seq);
            }
            Ok(None) => tracing::debug!(seq = frame.seq, "decoder produced no picture"),
            Err(e) => {
                tracing::warn!(seq = frame.seq, error = %e, "decode failed");
                gate.broken();
                gate.request_if_due(queue, "decode error");
            }
        }
    }
    tracing::debug!("decoder finished");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_blocks_until_keyframe() {
        let mut gate = KeyframeGate::default();
        assert!(gate.admit(false));
        gate.broken();
        assert!(!gate.admit(false));
        assert!(gate.admit(true));
        assert!(gate.admit(false));
    }

    #[test]
    fn gate_rate_limits_requests() {
        let mut gate = KeyframeGate::default();
        let t0 = Instant::now();
        assert!(!gate.should_request(t0));
        gate.broken();
        assert!(gate.should_request(t0));
        assert!(!gate.should_request(t0 + Duration::from_millis(500)));
        assert!(gate.should_request(t0 + KEYFRAME_RETRY));
        gate.admit(true);
        assert!(!gate.should_request(t0 + KEYFRAME_RETRY * 3));
    }

    #[test]
    fn slot_keeps_latest() {
        let slot = FrameSlot::default();
        let frame = |seq| I420Frame { seq, width: 2, height: 2, y: vec![0; 4], u: vec![0], v: vec![0], y_stride: 2, uv_stride: 1 };
        slot.store(frame(1));
        slot.store(frame(2));
        assert_eq!(slot.take().map(|f| f.seq), Some(2));
        assert!(slot.take().is_none());
    }
}
