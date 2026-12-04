//! Video encoder abstraction and the openh264 implementation.

use anyhow::{Context, Result};
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType};
use openh264::formats::YUVSlices;
use openh264::OpenH264API;

use super::RawFrame;

/// One encoded access unit.
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    /// H.264 Annex-B bytes (start-code delimited NAL units).
    pub data: Vec<u8>,
    pub keyframe: bool,
}

/// An encoder bound to one resolution; the pipeline builds a new one when the
/// source resolution changes. Implementations must accept I420 and NV12 input.
pub trait VideoEncoder: Send {
    /// Encodes one frame. `Ok(None)` means the encoder skipped it (e.g. rate
    /// control); a requested keyframe must then be produced on a later call.
    fn encode(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>>;
}

/// Creates an encoder for `(width, height, fps)`.
pub type EncoderFactory = Box<dyn Fn(u32, u32, u32) -> Result<Box<dyn VideoEncoder>> + Send>;

/// Factory for the default encoder; `bits_per_pixel` is per pixel per frame.
pub fn openh264_factory(bits_per_pixel: f64) -> EncoderFactory {
    Box::new(move |w, h, fps| Ok(Box::new(OpenH264Encoder::new(w, h, fps, bits_per_pixel)?) as Box<dyn VideoEncoder>))
}

/// Software H.264 encoder tuned for screen content.
pub struct OpenH264Encoder {
    inner: Encoder,
    /// openh264 initializes lazily on the first frame, which is always an IDR;
    /// forcing an intra frame before that is not supported.
    started: bool,
}

/// Target bitrate for the given bits per pixel per frame, within sane bounds.
pub fn target_bitrate(width: u32, height: u32, fps: u32, bits_per_pixel: f64) -> u32 {
    let bps = f64::from(width) * f64::from(height) * f64::from(fps) * bits_per_pixel;
    bps.clamp(500_000.0, 40_000_000.0) as u32
}

impl OpenH264Encoder {
    pub fn new(width: u32, height: u32, fps: u32, bits_per_pixel: f64) -> Result<Self> {
        let config = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(target_bitrate(width, height, fps, bits_per_pixel)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            // Rate control only works with frame skipping; skipped frames yield no output.
            .skip_frames(true)
            // Not supported for screen content; openh264 would turn them off with a warning.
            .adaptive_quantization(false)
            .background_detection(false);
        let inner = Encoder::with_api_config(OpenH264API::from_source(), config).context("create openh264 encoder")?;
        Ok(OpenH264Encoder { inner, started: false })
    }
}

impl VideoEncoder for OpenH264Encoder {
    fn encode(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
        let i420 = frame.to_i420();
        let (w, h) = (frame.width as usize, frame.height as usize);
        let luma = w * h;
        let (y, chroma) = i420.split_at(luma);
        let (u, v) = chroma.split_at(luma / 4);
        let source = YUVSlices::new((y, u, v), (w, h), (w, w / 2, w / 2));
        if force_keyframe && self.started {
            self.inner.force_intra_frame();
        }
        let stream = self.inner.encode(&source).context("openh264 encode")?;
        self.started = true;
        let keyframe = matches!(stream.frame_type(), FrameType::IDR | FrameType::I);
        let data = stream.to_vec();
        Ok((!data.is_empty()).then_some(EncodedFrame { data, keyframe }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::PixelFormat;

    #[test]
    fn encodes_annex_b_with_forced_keyframes() {
        let (w, h) = (64, 48);
        let mut enc = OpenH264Encoder::new(w, h, 30, 0.1).unwrap();
        // Small changes between frames so scene-change detection stays quiet.
        let frame = |dot: usize| {
            let mut data = vec![100; crate::video::yuv420_len(w, h)];
            data[dot] = 200;
            RawFrame::new(w, h, PixelFormat::Nv12, data, 0).unwrap()
        };
        let first = enc.encode(&frame(0), false).unwrap().unwrap();
        assert!(first.keyframe);
        assert_eq!(&first.data[..4], &[0, 0, 0, 1]);
        let second = enc.encode(&frame(1), false).unwrap().unwrap();
        assert!(!second.keyframe);
        let forced = enc.encode(&frame(2), true).unwrap().unwrap();
        assert!(forced.keyframe);
    }

    #[test]
    fn bitrate_scales_with_bits_per_pixel_and_stays_bounded() {
        assert_eq!(target_bitrate(1920, 1200, 30, 0.1), 6_912_000);
        assert_eq!(target_bitrate(1920, 1200, 30, 0.2), 13_824_000);
        assert_eq!(target_bitrate(64, 48, 30, 0.1), 500_000);
        assert_eq!(target_bitrate(5120, 2880, 60, 0.2), 40_000_000);
    }
}
