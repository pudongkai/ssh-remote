//! Encoder that uses a hardware encoder when it can and openh264 otherwise,
//! including when the hardware encoder fails halfway through a stream.

use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, Result};

use super::{EncodedFrame, EncoderFactory, EncoderSettings, OpenH264Encoder, RawFrame, VideoEncoder};

/// Why hardware encoding first failed on this connection; empty while it has
/// not. Clones share the record. It is never cleared: a new connection starts
/// with a new gate.
#[derive(Debug, Clone, Default)]
pub struct HardwareGate(Arc<OnceLock<String>>);

impl HardwareGate {
    fn close(&self, reason: String) {
        // Only the first reason is kept.
        let _ = self.0.set(reason);
    }

    fn failure(&self) -> Option<&str> {
        self.0.get().map(String::as_str)
    }
}

/// A hardware encoder and the names to log for it.
pub struct HardwareEncoder {
    pub encoder: Box<dyn VideoEncoder>,
    pub name: String,
    pub adapter: String,
}

/// Creates a hardware encoder for the stream starting with this frame, whose
/// picture is in graphics memory.
pub type HardwareFactory = Arc<dyn Fn(&RawFrame, EncoderSettings) -> Result<HardwareEncoder> + Send + Sync>;

/// Factory for encoders that prefer the ones `create` makes. After a hardware
/// failure recorded in `gate` they are all openh264.
pub fn prefer_hardware_factory(gate: HardwareGate, create: HardwareFactory) -> EncoderFactory {
    Box::new(move |settings| {
        Ok(Box::new(PreferHardware { settings, gate: gate.clone(), create: create.clone(), active: Active::Undecided }))
    })
}

enum Active {
    /// No frame seen yet.
    Undecided,
    Hardware(Box<dyn VideoEncoder>),
    Software(Box<OpenH264Encoder>),
}

struct PreferHardware {
    /// With the latest bitrate, whichever encoder is active.
    settings: EncoderSettings,
    gate: HardwareGate,
    create: HardwareFactory,
    active: Active,
}

impl PreferHardware {
    /// Picks the encoder for the stream starting with `frame`.
    fn choose(&mut self, frame: &RawFrame) -> Result<()> {
        if let Some(reason) = self.gate.failure() {
            let reason = format!("hardware encoding failed earlier on this connection: {reason}");
            return self.use_software(&reason);
        }
        if frame.gpu.is_none() {
            return self.use_software("frames are converted on the CPU");
        }
        match (self.create)(frame, self.settings) {
            Ok(HardwareEncoder { encoder, name, adapter }) => {
                let EncoderSettings { width, height, fps, bitrate, .. } = self.settings;
                tracing::info!(encoder = %name, %adapter, width, height, fps, bitrate, "using hardware encoder");
                self.active = Active::Hardware(encoder);
                Ok(())
            }
            Err(e) => self.use_software(&format!("cannot create hardware encoder: {e:#}")),
        }
    }

    fn use_software(&mut self, reason: &str) -> Result<()> {
        let EncoderSettings { width, height, fps, bitrate, .. } = self.settings;
        tracing::warn!(reason, "hardware encoding not used, falling back to openh264");
        self.active = Active::Software(Box::new(OpenH264Encoder::new(self.settings)?));
        tracing::info!(encoder = "openh264", width, height, fps, bitrate, "using software encoder");
        Ok(())
    }
}

impl VideoEncoder for PreferHardware {
    /// A frame the hardware encoder fails on is encoded again with openh264
    /// at once, so a screen that then stays static still shows it.
    fn encode(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
        if matches!(self.active, Active::Undecided) {
            self.choose(frame)?;
        }
        if let Active::Hardware(encoder) = &mut self.active {
            let result = match frame.gpu {
                Some(_) => encoder.encode(frame, force_keyframe),
                None => Err(anyhow!("frame is not in graphics memory")),
            };
            let error = match result {
                Ok(encoded) => return Ok(encoded),
                Err(e) => format!("{e:#}"),
            };
            // Releases the hardware encoder before openh264 is created.
            self.active = Active::Undecided;
            self.gate.close(error.clone());
            self.use_software(&format!("hardware encoder failed: {error}"))?;
        }
        match &mut self.active {
            Active::Software(encoder) => encoder.encode(frame, force_keyframe),
            _ => Err(anyhow!("no encoder")),
        }
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        self.settings.bitrate = bps;
        match &mut self.active {
            Active::Undecided => Ok(()),
            Active::Hardware(encoder) => encoder.set_bitrate(bps),
            Active::Software(encoder) => encoder.set_bitrate(bps),
        }
    }

    fn paces_minor_changes(&self) -> bool {
        match &self.active {
            Active::Undecided => true,
            Active::Hardware(encoder) => encoder.paces_minor_changes(),
            Active::Software(encoder) => encoder.paces_minor_changes(),
        }
    }

    fn settle_frames(&self) -> u32 {
        match &self.active {
            Active::Undecided => 0,
            Active::Hardware(encoder) => encoder.settle_frames(),
            Active::Software(encoder) => encoder.settle_frames(),
        }
    }
}

/// Hardware encoder for tests: outputs `[HARDWARE_MARK]` until `fail_encode` is set.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;

    pub const HARDWARE_MARK: u8 = 0xAA;

    #[derive(Default)]
    pub struct FakeHardware {
        pub created: AtomicU32,
        pub fail_create: AtomicBool,
        pub fail_encode: AtomicBool,
        pub fail_set_bitrate: AtomicBool,
        /// Bitrate the latest encoder was created with or changed to.
        pub bitrate: AtomicU32,
    }

    impl FakeHardware {
        pub fn factory(self: &Arc<Self>) -> HardwareFactory {
            let shared = self.clone();
            Arc::new(move |_, settings| {
                shared.created.fetch_add(1, Ordering::SeqCst);
                anyhow::ensure!(!shared.fail_create.load(Ordering::SeqCst), "no encoder");
                shared.bitrate.store(settings.bitrate, Ordering::SeqCst);
                let encoder = Box::new(FakeEncoder(shared.clone()));
                Ok(HardwareEncoder { encoder, name: "fake".into(), adapter: "fake".into() })
            })
        }

        pub fn created(&self) -> u32 {
            self.created.load(Ordering::SeqCst)
        }
    }

    struct FakeEncoder(Arc<FakeHardware>);

    impl VideoEncoder for FakeEncoder {
        fn encode(&mut self, _frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            anyhow::ensure!(!self.0.fail_encode.load(Ordering::SeqCst), "encoder broke");
            Ok(Some(EncodedFrame { data: vec![HARDWARE_MARK], keyframe: force }))
        }

        fn set_bitrate(&mut self, bps: u32) -> Result<()> {
            anyhow::ensure!(!self.0.fail_set_bitrate.load(Ordering::SeqCst), "bitrate is fixed");
            self.0.bitrate.store(bps, Ordering::SeqCst);
            Ok(())
        }

        fn paces_minor_changes(&self) -> bool {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::test_support::{FakeHardware, HARDWARE_MARK};
    use super::*;
    use crate::video::{yuv420_len, FakePicture, PixelFormat};

    const W: u32 = 64;
    const H: u32 = 48;

    fn gpu_frame() -> RawFrame {
        RawFrame::on_gpu(W, H, Arc::new(FakePicture(Some(vec![100; yuv420_len(W, H)]))), 0).unwrap()
    }

    fn lost_frame() -> RawFrame {
        RawFrame::on_gpu(W, H, Arc::new(FakePicture(None)), 0).unwrap()
    }

    fn memory_frame() -> RawFrame {
        RawFrame::new(W, H, PixelFormat::I420, vec![100; yuv420_len(W, H)], 0).unwrap()
    }

    const SETTINGS: EncoderSettings = EncoderSettings { width: W, height: H, fps: 30, bitrate: 500_000, max_bitrate: 500_000 };

    fn build(hardware: &Arc<FakeHardware>, gate: &HardwareGate) -> Box<dyn VideoEncoder> {
        prefer_hardware_factory(gate.clone(), hardware.factory())(SETTINGS).unwrap()
    }

    fn assert_software_keyframe(encoded: Option<EncodedFrame>) {
        let encoded = encoded.expect("openh264 output");
        assert!(encoded.keyframe);
        assert_eq!(&encoded.data[..4], &[0, 0, 0, 1]);
    }

    #[test]
    fn uses_hardware_for_gpu_frames_and_does_not_pace_them() {
        let (hardware, gate) = (Arc::new(FakeHardware::default()), HardwareGate::default());
        let mut encoder = build(&hardware, &gate);
        assert!(encoder.paces_minor_changes(), "undecided before the first frame");
        assert_eq!(encoder.encode(&gpu_frame(), true).unwrap().unwrap().data, vec![HARDWARE_MARK]);
        assert!(!encoder.paces_minor_changes());
        assert_eq!(hardware.created(), 1);
    }

    #[test]
    fn creation_failure_falls_back_without_closing_the_gate() {
        let (hardware, gate) = (Arc::new(FakeHardware::default()), HardwareGate::default());
        hardware.fail_create.store(true, Ordering::SeqCst);
        let mut encoder = build(&hardware, &gate);
        assert_software_keyframe(encoder.encode(&gpu_frame(), true).unwrap());
        assert!(encoder.paces_minor_changes());
        encoder.encode(&gpu_frame(), false).unwrap();
        assert_eq!(hardware.created(), 1, "tried once per encoder");

        hardware.fail_create.store(false, Ordering::SeqCst);
        let mut rebuilt = build(&hardware, &gate);
        assert_eq!(rebuilt.encode(&gpu_frame(), true).unwrap().unwrap().data, vec![HARDWARE_MARK]);
    }

    #[test]
    fn encode_failure_yields_a_software_keyframe_for_the_same_frame() {
        let (hardware, gate) = (Arc::new(FakeHardware::default()), HardwareGate::default());
        let mut encoder = build(&hardware, &gate);
        encoder.encode(&gpu_frame(), true).unwrap();
        hardware.fail_encode.store(true, Ordering::SeqCst);
        assert_software_keyframe(encoder.encode(&gpu_frame(), false).unwrap());
        assert!(encoder.paces_minor_changes());
        assert_eq!(gate.failure(), Some("encoder broke"));

        hardware.fail_encode.store(false, Ordering::SeqCst);
        assert_software_keyframe(build(&hardware, &gate).encode(&gpu_frame(), true).unwrap());
        assert_eq!(hardware.created(), 1, "same connection stays on openh264");
        build(&hardware, &HardwareGate::default()).encode(&gpu_frame(), true).unwrap();
        assert_eq!(hardware.created(), 2, "new connection tries hardware again");
    }

    #[test]
    fn memory_frames_use_software() {
        let (hardware, gate) = (Arc::new(FakeHardware::default()), HardwareGate::default());
        assert_software_keyframe(build(&hardware, &gate).encode(&memory_frame(), true).unwrap());
        assert_eq!((hardware.created(), gate.failure()), (0, None));

        let mut encoder = build(&hardware, &gate);
        encoder.encode(&gpu_frame(), true).unwrap();
        assert_software_keyframe(encoder.encode(&memory_frame(), false).unwrap());
        assert!(gate.failure().is_some());
    }

    #[test]
    fn failed_read_back_is_an_error_and_the_next_encoder_is_software() {
        let (hardware, gate) = (Arc::new(FakeHardware::default()), HardwareGate::default());
        let mut encoder = build(&hardware, &gate);
        encoder.encode(&gpu_frame(), true).unwrap();
        hardware.fail_encode.store(true, Ordering::SeqCst);
        assert!(encoder.encode(&lost_frame(), false).is_err());
        assert_software_keyframe(build(&hardware, &gate).encode(&gpu_frame(), true).unwrap());
    }

    fn preferring(hardware: &Arc<FakeHardware>) -> PreferHardware {
        PreferHardware {
            settings: SETTINGS,
            gate: HardwareGate::default(),
            create: hardware.factory(),
            active: Active::Undecided,
        }
    }

    fn software_bitrate(encoder: &PreferHardware) -> u32 {
        match &encoder.active {
            Active::Software(software) => software.settings().bitrate,
            _ => panic!("not on openh264"),
        }
    }

    #[test]
    fn bitrate_set_before_the_first_frame_creates_the_encoder() {
        let hardware = Arc::new(FakeHardware::default());
        let mut encoder = preferring(&hardware);
        encoder.set_bitrate(70_000).unwrap();
        assert_eq!(hardware.created(), 0);
        encoder.encode(&gpu_frame(), true).unwrap();
        assert_eq!(hardware.bitrate.load(Ordering::SeqCst), 70_000);

        let mut software = preferring(&hardware);
        software.set_bitrate(80_000).unwrap();
        software.encode(&memory_frame(), true).unwrap();
        assert_eq!(software_bitrate(&software), 80_000);
    }

    #[test]
    fn falling_back_keeps_the_latest_bitrate() {
        let hardware = Arc::new(FakeHardware::default());
        let mut encoder = preferring(&hardware);
        encoder.encode(&gpu_frame(), true).unwrap();
        encoder.set_bitrate(90_000).unwrap();
        assert_eq!(hardware.bitrate.load(Ordering::SeqCst), 90_000);
        hardware.fail_set_bitrate.store(true, Ordering::SeqCst);
        assert!(encoder.set_bitrate(60_000).is_err());

        hardware.fail_encode.store(true, Ordering::SeqCst);
        assert_software_keyframe(encoder.encode(&gpu_frame(), false).unwrap());
        assert_eq!(software_bitrate(&encoder), 60_000);
        encoder.set_bitrate(120_000).unwrap();
        assert_eq!(software_bitrate(&encoder), 120_000);
    }
}
