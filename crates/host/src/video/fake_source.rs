//! Synthetic capture source: a gradient background with a bouncing colored
//! square, emitted as I420 at the requested fps. Lets the whole pipeline run
//! without screen-recording permission.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sshr_proto::time::now_us;

use super::{output_size, yuv420_len, FrameSlot, PixelFormat, RawFrame};
use crate::platform::{CaptureConfig, CaptureHandle, FrameSource, Notices};

const BLOCK: u32 = 96;
const SPEED_PX: i64 = 7;

/// Native size of the fake screen in pixels; output is scaled to `max_width`.
pub struct FakeSource {
    width: u32,
    height: u32,
}

impl FakeSource {
    pub fn new(width: u32, height: u32) -> Self {
        FakeSource { width, height }
    }
}

impl FrameSource for FakeSource {
    fn start(self: Box<Self>, config: &CaptureConfig, slot: Arc<FrameSlot>, _notices: Notices) -> Result<Box<dyn CaptureHandle>> {
        let (width, height) = output_size(self.width, self.height, 1.0, config.max_width);
        let interval = Duration::from_secs(1) / config.fps.max(1);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::Builder::new()
            .name("fake-capture".into())
            .spawn(move || generate(Painter::new(width, height), interval, &slot, &flag))
            .context("spawn fake capture thread")?;
        tracing::info!(width, height, fps = config.fps, "fake capture started");
        Ok(Box::new(FakeCaptureHandle { stop, thread: Some(thread) }))
    }
}

fn generate(mut painter: Painter, interval: Duration, slot: &FrameSlot, stop: &AtomicBool) {
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) && !slot.is_closed() {
        let data = painter.next_frame();
        match RawFrame::new(painter.width, painter.height, PixelFormat::I420, data, now_us()) {
            Ok(frame) => slot.put(frame),
            Err(e) => {
                tracing::error!(error = %e, "fake capture produced an invalid frame");
                return;
            }
        }
        next += interval;
        let now = Instant::now();
        if next > now {
            thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

struct FakeCaptureHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CaptureHandle for FakeCaptureHandle {
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
            tracing::info!("fake capture stopped");
        }
    }
}

impl Drop for FakeCaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Draws successive frames; the background is rendered once and copied.
struct Painter {
    width: u32,
    height: u32,
    background: Vec<u8>,
    pos: (i64, i64),
    vel: (i64, i64),
    frame_no: u64,
}

impl Painter {
    fn new(width: u32, height: u32) -> Self {
        let mut background = vec![128u8; yuv420_len(width, height)];
        for (y, row) in background[..(width * height) as usize].chunks_mut(width as usize).enumerate() {
            for (x, px) in row.iter_mut().enumerate() {
                *px = (16 + (x * 160 / width as usize) + (y * 60 / height as usize)) as u8;
            }
        }
        Painter { width, height, background, pos: (0, 0), vel: (SPEED_PX, SPEED_PX / 2 + 1), frame_no: 0 }
    }

    fn next_frame(&mut self) -> Vec<u8> {
        let mut data = self.background.clone();
        let block = BLOCK.min(self.width).min(self.height) & !1;
        let max = (i64::from(self.width - block), i64::from(self.height - block));
        self.pos = bounce(self.pos, &mut self.vel, max);
        let hue = (self.frame_no / 30 % 4) as usize;
        let (u, v) = [(90, 240), (54, 34), (240, 110), (16, 146)][hue];
        self.fill_block(&mut data, block, (235, u, v));
        self.frame_no += 1;
        data
    }

    /// Paints a `block`-sized square at `self.pos` with the given Y/U/V values.
    fn fill_block(&self, data: &mut [u8], block: u32, (yv, uv, vv): (u8, u8, u8)) {
        let (w, h) = (self.width as usize, self.height as usize);
        let (bx, by, b) = (self.pos.0 as usize & !1, self.pos.1 as usize & !1, block as usize);
        let (luma, chroma) = data.split_at_mut(w * h);
        for row in luma.chunks_mut(w).skip(by).take(b) {
            row[bx..bx + b].fill(yv);
        }
        let (u_plane, v_plane) = chroma.split_at_mut(w * h / 4);
        for plane_val in [(u_plane, uv), (v_plane, vv)] {
            for row in plane_val.0.chunks_mut(w / 2).skip(by / 2).take(b / 2) {
                row[bx / 2..(bx + b) / 2].fill(plane_val.1);
            }
        }
    }
}

/// Advances `pos` by `vel`, reflecting off `0..=max` on each axis.
fn bounce(pos: (i64, i64), vel: &mut (i64, i64), max: (i64, i64)) -> (i64, i64) {
    let step = |p: i64, v: &mut i64, m: i64| {
        let n = p + *v;
        if n < 0 || n > m {
            *v = -*v;
        }
        n.clamp(0, m)
    };
    (step(pos.0, &mut vel.0, max.0), step(pos.1, &mut vel.1, max.1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::SelectedDisplay;
    use crate::video::SlotWait;
    use sshr_proto::DisplayInfo;

    #[test]
    fn frames_change_over_time() {
        let mut painter = Painter::new(320, 180);
        let a = painter.next_frame();
        let b = painter.next_frame();
        assert_eq!(a.len(), yuv420_len(320, 180));
        assert_ne!(a, b);
    }

    #[test]
    fn delivers_frames_until_stopped() {
        let slot = Arc::new(FrameSlot::new());
        let display = SelectedDisplay { index: 0, info: DisplayInfo { id: 1, width_pt: 64, height_pt: 48, scale: 1.0 } };
        let config = CaptureConfig { display, max_width: 1920, fps: 100 };
        let mut handle = Box::new(FakeSource::new(64, 48)).start(&config, slot.clone(), Notices::new(sshr_proto::send_queue().0)).unwrap();
        match slot.take_timeout(Duration::from_secs(2)) {
            SlotWait::Frame(f) => assert_eq!((f.width, f.height, f.format), (64, 48, PixelFormat::I420)),
            other => panic!("no frame: {other:?}"),
        }
        handle.stop();
        handle.stop();
    }
}
