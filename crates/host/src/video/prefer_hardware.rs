//! Encoder that uses a hardware encoder when it can and openh264 otherwise,
//! including when the hardware encoder keeps failing halfway through a stream.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use super::{EncodedFrame, EncoderFactory, EncoderSettings, OpenH264Encoder, RawFrame, VideoEncoder};

/// A hardware encoder that fails is replaced by a new one, unless the previous
/// failure was less than this long ago.
const FAILURE_WINDOW: Duration = Duration::from_secs(60);

/// Failures of hardware encoding on this connection. Clones share the record.
/// Once closed, a gate stays closed: a new connection starts with a new one.
#[derive(Debug, Clone, Default)]
pub struct HardwareGate(Arc<Failures>);

#[derive(Debug, Default)]
struct Failures {
    last: Mutex<Option<Instant>>,
    /// Why the gate was closed; empty while it is open.
    closed: OnceLock<String>,
}

impl HardwareGate {
    /// Records a failure at `now`; false if the encoder had failed shortly before.
    fn may_restart(&self, now: Instant) -> bool {
        let mut last = self.0.last.lock().unwrap_or_else(PoisonError::into_inner);
        let previous = last.replace(now);
        previous.is_none_or(|t| now.saturating_duration_since(t) >= FAILURE_WINDOW)
    }

    fn close(&self, reason: String) {
        // Only the first reason is kept.
        let _ = self.0.closed.set(reason);
    }

    fn failure(&self) -> Option<&str> {
        self.0.closed.get().map(String::as_str)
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

/// Factory for encoders that prefer the ones `create` makes. Once `gate` is
/// closed they are all openh264.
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
        self.start_hardware(frame).or_else(|e| self.use_software(&format!("cannot create hardware encoder: {e:#}")))
    }

    fn start_hardware(&mut self, frame: &RawFrame) -> Result<()> {
        let HardwareEncoder { encoder, name, adapter } = (self.create)(frame, self.settings)?;
        let EncoderSettings { width, height, fps, bitrate, .. } = self.settings;
        tracing::info!(encoder = %name, %adapter, width, height, fps, bitrate, "using hardware encoder");
        self.active = Active::Hardware(encoder);
        Ok(())
    }

    /// Encodes with the hardware encoder. One that fails is replaced once by a
    /// new one, which starts with a keyframe. On an error none is active.
    fn encode_on_hardware(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
        let error = match self.try_hardware(frame, force_keyframe) {
            Ok(encoded) => return Ok(encoded),
            Err(e) => e,
        };
        if frame.gpu.is_none() || !self.gate.may_restart(Instant::now()) {
            return Err(error);
        }
        tracing::warn!(error = format!("{error:#}"), "hardware encoder failed, starting a new one");
        self.start_hardware(frame).with_context(|| format!("cannot restart after: {error:#}"))?;
        self.try_hardware(frame, true)
    }

    /// Releases the hardware encoder if it fails, so another one can be created.
    fn try_hardware(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
        let Active::Hardware(encoder) = &mut self.active else { bail!("no hardware encoder") };
        let result = match frame.gpu {
            Some(_) => encoder.encode(frame, force_keyframe),
            None => Err(anyhow!("frame is not in graphics memory")),
        };
        result.inspect_err(|_| self.active = Active::Undecided)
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
    /// A frame the hardware encoder fails on is encoded again at once, so a
    /// screen that then stays static still shows it.
    fn encode(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
        if matches!(self.active, Active::Undecided) {
            self.choose(frame)?;
        }
        if matches!(self.active, Active::Hardware(_)) {
            let error = match self.encode_on_hardware(frame, force_keyframe) {
                Ok(encoded) => return Ok(encoded),
                Err(e) => format!("{e:#}"),
            };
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

/// Hardware encoder for tests: outputs `[HARDWARE_MARK]` until `fail_encode` is
/// set. The first `broken` ones always fail.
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
        /// This many encoders fail, starting with the first one created.
        pub broken: AtomicU32,
        pub fail_set_bitrate: AtomicBool,
        /// Bitrate the latest encoder was created with or changed to.
        pub bitrate: AtomicU32,
    }

    impl FakeHardware {
        pub fn factory(self: &Arc<Self>) -> HardwareFactory {
            let shared = self.clone();
            Arc::new(move |_, settings| {
                let number = shared.created.fetch_add(1, Ordering::SeqCst);
                anyhow::ensure!(!shared.fail_create.load(Ordering::SeqCst), "no encoder");
                shared.bitrate.store(settings.bitrate, Ordering::SeqCst);
                let encoder = Box::new(FakeEncoder { shared: shared.clone(), number });
                Ok(HardwareEncoder { encoder, name: "fake".into(), adapter: "fake".into() })
            })
        }

        pub fn created(&self) -> u32 {
            self.created.load(Ordering::SeqCst)
        }
    }

    struct FakeEncoder {
        shared: Arc<FakeHardware>,
        /// How many were created before it.
        number: u32,
    }

    impl VideoEncoder for FakeEncoder {
        fn encode(&mut self, _frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            let broken = self.number < self.shared.broken.load(Ordering::SeqCst);
            anyhow::ensure!(!broken && !self.shared.fail_encode.load(Ordering::SeqCst), "encoder broke");
            Ok(Some(EncodedFrame { data: vec![HARDWARE_MARK], keyframe: force }))
        }

        fn set_bitrate(&mut self, bps: u32) -> Result<()> {
            anyhow::ensure!(!self.shared.fail_set_bitrate.load(Ordering::SeqCst), "bitrate is fixed");
            self.shared.bitrate.store(bps, Ordering::SeqCst);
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
        assert_eq!(hardware.created(), 2, "same connection stays on openh264 after one restart");
        build(&hardware, &HardwareGate::default()).encode(&gpu_frame(), true).unwrap();
        assert_eq!(hardware.created(), 3, "new connection tries hardware again");
    }

    #[test]
    fn a_failed_hardware_encoder_is_replaced_by_a_new_one() {
        let hardware = Arc::new(FakeHardware::default());
        let mut encoder = preferring(&hardware);
        encoder.encode(&gpu_frame(), true).unwrap();
        encoder.set_bitrate(70_000).unwrap();
        hardware.broken.store(1, Ordering::SeqCst);
        let encoded = encoder.encode(&gpu_frame(), false).unwrap().unwrap();
        assert_eq!((encoded.data, encoded.keyframe), (vec![HARDWARE_MARK], true));
        assert_eq!((hardware.created(), encoder.gate.failure()), (2, None));
        assert_eq!(hardware.bitrate.load(Ordering::SeqCst), 70_000);

        // The new one fails soon after, which closes the gate.
        hardware.broken.store(2, Ordering::SeqCst);
        assert_software_keyframe(encoder.encode(&gpu_frame(), false).unwrap());
        assert_eq!((hardware.created(), encoder.gate.failure()), (2, Some("encoder broke")));
    }

    #[test]
    fn only_failures_in_quick_succession_prevent_a_restart() {
        let (gate, start) = (HardwareGate::default(), Instant::now());
        let after = |seconds| start + Duration::from_secs(seconds);
        assert!(gate.may_restart(start));
        assert!(gate.clone().may_restart(after(60)));
        assert!(!gate.may_restart(after(119)), "counted from the latest failure");
    }

    #[test]
    fn failed_restart_falls_back() {
        let (hardware, gate) = (Arc::new(FakeHardware::default()), HardwareGate::default());
        let mut encoder = build(&hardware, &gate);
        encoder.encode(&gpu_frame(), true).unwrap();
        hardware.broken.store(1, Ordering::SeqCst);
        hardware.fail_create.store(true, Ordering::SeqCst);
        assert_software_keyframe(encoder.encode(&gpu_frame(), false).unwrap());
        let reason = gate.failure().unwrap();
        assert!(reason.contains("encoder broke") && reason.contains("no encoder"), "{reason}");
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
