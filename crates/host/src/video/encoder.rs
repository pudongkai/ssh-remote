//! Video encoder abstraction and the openh264 implementation.

use anyhow::{ensure, Context, Result};
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType};
use openh264::formats::YUVSlices;
use openh264::OpenH264API;
use openh264_sys2::{SBitrateInfo, ENCODER_OPTION, ENCODER_OPTION_BITRATE, ENCODER_OPTION_MAX_BITRATE, SPATIAL_LAYER_0};

use super::RawFrame;

/// One encoded access unit.
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    /// H.264 Annex-B bytes (start-code delimited NAL units).
    pub data: Vec<u8>,
    pub keyframe: bool,
}

/// Keyframe interval, in frames, given to encoders that insert keyframes on
/// their own: the largest one graphics cards take. The encoder thread decides
/// when keyframes are due.
pub const ENCODER_GOP_FRAMES: u32 = 65_535;

/// What an encoder is created for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Bits per second if `fps` frames are encoded each second. Encoders
    /// assume that rate, so this really sets the size of each frame.
    pub bitrate: u32,
    /// Highest bitrate the preset allows; `bitrate` is lower on a slow link.
    pub max_bitrate: u32,
}

/// An encoder bound to one resolution; the pipeline builds a new one when the
/// source resolution changes. Implementations must accept I420 and NV12 input;
/// only encoders behind `PreferHardware` may be limited to `RawFrame::gpu`.
pub trait VideoEncoder: Send {
    /// Encodes one frame. `Ok(None)` means the encoder skipped it (e.g. rate
    /// control); a requested keyframe must then be produced on a later call.
    fn encode(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>>;

    /// Changes the bitrate (see `EncoderSettings::bitrate`) from the next frame
    /// on without starting a new stream. After an error the encoder can still
    /// be used.
    fn set_bitrate(&mut self, bps: u32) -> Result<()>;

    /// Whether minor changes are encoded at a reduced rate to save CPU.
    fn paces_minor_changes(&self) -> bool {
        true
    }

    /// How often to encode a large frame again before the next one, so that the
    /// encoder regains the bitrate it used up. It counts frames, not time.
    fn settle_frames(&self) -> u32 {
        0
    }
}

/// Creates an encoder with the given settings.
pub type EncoderFactory = Box<dyn Fn(EncoderSettings) -> Result<Box<dyn VideoEncoder>> + Send>;

/// Factory for the default encoder.
pub fn openh264_factory() -> EncoderFactory {
    Box::new(|settings| Ok(Box::new(OpenH264Encoder::new(settings)?)))
}

/// Target bitrate for the given bits per pixel per frame, within sane bounds.
pub fn target_bitrate(width: u32, height: u32, fps: u32, bits_per_pixel: f64) -> u32 {
    let bps = f64::from(width) * f64::from(height) * f64::from(fps) * bits_per_pixel;
    bps.clamp(500_000.0, 40_000_000.0) as u32
}

/// Encoder bitrate at which an average frame has `bytes` bytes. Limited to what
/// the encoders' signed 32-bit settings hold.
pub fn bitrate_for_frame_bytes(bytes: usize, fps: u32) -> u32 {
    let bps = (bytes as u64).saturating_mul(8).saturating_mul(u64::from(fps.max(1)));
    bps.min(i32::MAX as u64) as u32
}

/// Average frame size in bytes at an encoder bitrate; the inverse of
/// `bitrate_for_frame_bytes`.
pub fn frame_bytes_for_bitrate(bitrate: u32, fps: u32) -> usize {
    (u64::from(bitrate) / (8 * u64::from(fps.max(1)))) as usize
}

/// `bps` for encoders that take a signed value.
pub(crate) fn signed_bitrate(bps: u32) -> Result<i32> {
    let signed = i32::try_from(bps).context("bitrate too high")?;
    ensure!(signed > 0, "bitrate is zero");
    Ok(signed)
}

/// Software H.264 encoder tuned for screen content.
pub struct OpenH264Encoder {
    inner: Encoder,
    settings: EncoderSettings,
    /// openh264 initializes lazily on the first frame, which is always an IDR;
    /// forcing an intra frame or setting options before that is not supported.
    started: bool,
}

impl OpenH264Encoder {
    pub fn new(settings: EncoderSettings) -> Result<Self> {
        Ok(OpenH264Encoder { inner: create_openh264(settings)?, settings, started: false })
    }

    /// The settings in effect, with the latest bitrate.
    #[cfg(test)]
    pub(crate) fn settings(&self) -> EncoderSettings {
        self.settings
    }

    fn set_option(&mut self, option: ENCODER_OPTION, bitrate: i32) -> Result<()> {
        let mut info = SBitrateInfo { iLayer: SPATIAL_LAYER_0, iBitrate: bitrate };
        // SAFETY: the encoder is initialized, and both bitrate options take a
        // pointer to an `SBitrateInfo`, which is only read during the call.
        let code = unsafe { self.inner.raw_api().set_option(option, (&raw mut info).cast()) };
        ensure!(code == 0, "openh264 rejected bitrate {bitrate} for option {option}: {code}");
        Ok(())
    }
}

fn create_openh264(settings: EncoderSettings) -> Result<Encoder> {
    signed_bitrate(settings.bitrate)?;
    let config = EncoderConfig::new()
        .usage_type(UsageType::ScreenContentRealTime)
        .rate_control_mode(RateControlMode::Bitrate)
        .bitrate(BitRate::from_bps(settings.bitrate))
        .max_frame_rate(FrameRate::from_hz(settings.fps as f32))
        // Rate control only works with frame skipping; skipped frames yield no output.
        .skip_frames(true)
        // Not supported for screen content; openh264 would turn them off with a warning.
        .adaptive_quantization(false)
        .background_detection(false);
    Encoder::with_api_config(OpenH264API::from_source(), config).context("create openh264 encoder")
}

impl VideoEncoder for OpenH264Encoder {
    fn encode(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
        let i420 = frame.to_i420()?;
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

    fn settle_frames(&self) -> u32 {
        2
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        let bitrate = signed_bitrate(bps)?;
        let settings = EncoderSettings { bitrate: bps, ..self.settings };
        if !self.started {
            self.inner = create_openh264(settings)?;
        } else if bps < self.settings.bitrate {
            // openh264 rejects any step that leaves the target above the maximum.
            self.set_option(ENCODER_OPTION_BITRATE, bitrate)?;
            self.set_option(ENCODER_OPTION_MAX_BITRATE, bitrate)?;
        } else {
            self.set_option(ENCODER_OPTION_MAX_BITRATE, bitrate)?;
            self.set_option(ENCODER_OPTION_BITRATE, bitrate)?;
        }
        self.settings = settings;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::test_support::{check_bitrate_phases, scroll_with_bitrate_changes, text_page};
    use crate::video::PixelFormat;

    #[test]
    fn encodes_annex_b_with_forced_keyframes() {
        let (w, h) = (64, 48);
        let mut enc = OpenH264Encoder::new(EncoderSettings { width: w, height: h, fps: 30, bitrate: 500_000, max_bitrate: 500_000 }).unwrap();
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

    #[test]
    fn frame_bytes_and_bitrate_convert_both_ways() {
        assert_eq!(bitrate_for_frame_bytes(69_120, 30), 16_588_800);
        assert_eq!(frame_bytes_for_bitrate(16_588_800, 30), 69_120);
        assert_eq!(bitrate_for_frame_bytes(2_000, 30), 480_000, "no lower bound");
        assert_eq!(bitrate_for_frame_bytes(usize::MAX, 60), i32::MAX as u32);
        assert_eq!(bitrate_for_frame_bytes(1_000, 0), 8_000);
        assert_eq!(frame_bytes_for_bitrate(u32::MAX, 0), u32::MAX as usize / 8);
    }

    #[test]
    fn bitrate_can_drop_to_an_eighth_and_return() {
        let (width, height, fps) = (2560, 1440, 30);
        let bitrate = target_bitrate(width, height, fps, 0.15);
        let settings = EncoderSettings { width, height, fps, bitrate, max_bitrate: bitrate };
        let mut encoder = OpenH264Encoder::new(settings).unwrap();
        let phases = scroll_with_bitrate_changes(&mut encoder, settings, |scroll| text_page(width, height, scroll));
        check_bitrate_phases("openh264", &phases);
    }

    /// The first frame already uses a bitrate set before it, and a stream
    /// started low can go above the bitrate it was created with.
    #[test]
    fn bitrate_set_before_the_first_frame_is_used_to_create_the_stream() {
        let settings = EncoderSettings { width: 640, height: 360, fps: 30, bitrate: 8_000_000, max_bitrate: 8_000_000 };
        let first_frame = |bitrate, change: Option<u32>| {
            let mut encoder = OpenH264Encoder::new(EncoderSettings { bitrate, ..settings }).unwrap();
            if let Some(bps) = change {
                encoder.set_bitrate(bps).unwrap();
            }
            let data = encoder.encode(&text_page(640, 360, 0), true).unwrap().unwrap().data;
            (encoder, data)
        };
        let (mut encoder, changed) = first_frame(8_000_000, Some(480_000));
        assert_eq!(changed, first_frame(480_000, None).1);
        assert_ne!(changed, first_frame(8_000_000, None).1);
        encoder.set_bitrate(40_000_000).unwrap();
        encoder.set_bitrate(480_000).unwrap();
        assert!(encoder.set_bitrate(0).is_err());
        assert!(encoder.set_bitrate(u32::MAX).is_err());
    }
}
