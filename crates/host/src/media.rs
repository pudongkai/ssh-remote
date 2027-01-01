//! Per-session platform resources: capture + encoder, input injector and
//! clipboard hook, plus dispatch of client media/input messages to them.

use std::sync::Arc;
use std::time::Instant;

use sshr_proto::time::now_us;
use sshr_proto::{DisplayInfo, Hello, Message, Os, Quality, SendQueue};

use sshr_clipboard::ClipboardSync;

use crate::input_common::{caps_lock_keys, CAPS_LOCK};
use crate::platform::{CaptureConfig, CaptureHandle, InputEvent, InputInjector, Notices, Platform, SelectedDisplay};
use crate::video::{spawn_encoder, EncoderHandle, FrameSlot, HardwareGate, LinkControl, StreamSettings};

pub const DEFAULT_FPS: u32 = 30;
pub const MAX_FPS: u32 = 60;

/// Capture width cap and encoder bitrate for one `Quality`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preset {
    pub max_width: u32,
    /// Bits per pixel per frame.
    pub bits_per_pixel: f64,
}

/// `Original` stops at 4096 wide; `output_size` also keeps every frame within
/// H.264's largest frame size.
pub fn preset(quality: Quality) -> Preset {
    match quality {
        Quality::Standard => Preset { max_width: 1920, bits_per_pixel: 0.1 },
        Quality::High => Preset { max_width: 2560, bits_per_pixel: 0.15 },
        Quality::Original => Preset { max_width: 4096, bits_per_pixel: 0.2 },
    }
}

/// What video was requested with; kept to restart it at another quality.
struct VideoParams {
    display: SelectedDisplay,
    fps: u32,
    quality: Quality,
}

pub struct Media {
    video: Option<VideoParams>,
    capture: Option<Box<dyn CaptureHandle>>,
    encoder: Option<EncoderHandle>,
    injector: Option<Box<dyn InputInjector>>,
    clipboard: Box<dyn ClipboardSync>,
    /// The controller's OS, for converting its Caps Lock convention.
    client_os: Os,
    /// Host Caps Lock state as set through this session (see `caps_lock_keys`).
    caps_on: bool,
    /// Only the first injection error is logged at warn level to avoid flooding.
    input_error_logged: bool,
    stopped: bool,
    /// Shared by every encoder of this connection, so hardware encoding stays
    /// off after a failure even when video restarts.
    hardware_gate: HardwareGate,
    /// Likewise shared, so a changed quality keeps what is known about the link.
    link: LinkControl,
}

/// Resolves `Hello.display` against the advertised display list.
pub fn select_display(displays: &[DisplayInfo], index: u32) -> Result<SelectedDisplay, String> {
    displays
        .get(index as usize)
        .map(|info| SelectedDisplay { index: index as usize, info: info.clone() })
        .ok_or_else(|| format!("display index {index} out of range ({} displays)", displays.len()))
}

/// Applies the fps default (0 means "host default") and bound, and the quality's width cap.
pub fn capture_config(display: SelectedDisplay, quality: Quality, fps: u32) -> CaptureConfig {
    let fps = if fps == 0 { DEFAULT_FPS } else { fps.min(MAX_FPS) };
    CaptureConfig { display, max_width: preset(quality).max_width, fps }
}

impl Media {
    /// Starts capture, encoding, input and clipboard. Missing pieces (no
    /// permission, unsupported platform) are logged and left disabled; only an
    /// invalid display index is fatal.
    pub fn start(platform: &dyn Platform, hello: &Hello, displays: &[DisplayInfo], queue: &SendQueue) -> Result<Self, String> {
        let mut clipboard = platform.clipboard();
        clipboard.start(queue.clone());
        let mut media = Media {
            video: None,
            capture: None,
            encoder: None,
            injector: None,
            clipboard,
            client_os: hello.client_os,
            caps_on: false,
            input_error_logged: false,
            stopped: false,
            hardware_gate: HardwareGate::default(),
            link: LinkControl::new(Instant::now()),
        };
        if displays.is_empty() {
            tracing::warn!("no displays available; video and input disabled");
            return Ok(media);
        }
        let display = select_display(displays, hello.display)?;
        media.injector = platform
            .input_injector(&display)
            .inspect_err(|e| tracing::warn!(error = %e, "input injection unavailable"))
            .ok();
        media.video = Some(VideoParams { display, fps: hello.fps, quality: hello.quality });
        media.start_video(platform, queue);
        Ok(media)
    }

    /// Restarts capture and encoding with new settings (`fps` as in `Hello`);
    /// the new stream begins with a keyframe, possibly at another resolution.
    pub fn set_video(&mut self, platform: &dyn Platform, quality: Quality, fps: u32, queue: &SendQueue) {
        let Some(params) = &mut self.video else { return };
        if self.stopped || (params.quality, params.fps) == (quality, fps) {
            return;
        }
        tracing::info!(?quality, fps, "changing video settings");
        params.quality = quality;
        params.fps = fps;
        self.stop_video();
        self.start_video(platform, queue);
    }

    fn start_video(&mut self, platform: &dyn Platform, queue: &SendQueue) {
        let Some(params) = &self.video else { return };
        let config = capture_config(params.display.clone(), params.quality, params.fps);
        let quality = params.quality;
        let slot = Arc::new(FrameSlot::new());
        let factory = platform.encoder_factory(&self.hardware_gate);
        let settings = StreamSettings { fps: config.fps, bits_per_pixel: preset(quality).bits_per_pixel };
        let encoder = spawn_encoder(slot.clone(), queue.clone(), settings, self.link.clone(), factory);
        match platform.frame_source().and_then(|source| source.start(&config, slot, Notices::new(queue.clone()))) {
            Ok(capture) => {
                tracing::info!(display = config.display.index, ?quality, max_width = config.max_width, fps = config.fps, "video started");
                self.capture = Some(capture);
                self.encoder = Some(encoder);
            }
            Err(e) => tracing::error!(error = %e, "capture unavailable; video disabled"),
        }
    }

    /// Updates the state of the link from any incoming message.
    pub fn track_link(&self, msg: &Message, queue: &SendQueue) {
        let (now, ts_us) = (Instant::now(), now_us());
        let ping = {
            let mut link = self.link.lock();
            match msg {
                Message::VideoAck { next_seq } => link.on_ack(*next_seq, now),
                Message::Pong { ts_us } => link.on_pong(*ts_us, now),
                _ => link.on_other_message(),
            }
            // The client's pings come regularly even while the screen is static.
            matches!(msg, Message::VideoAck { .. } | Message::Ping { .. }) && link.take_ping(ts_us, now)
        };
        if ping {
            let _ = queue.send(Message::Ping { ts_us });
        }
        if let (Message::VideoAck { .. }, Some(encoder)) = (msg, &self.encoder) {
            encoder.wake();
        }
    }

    /// Handles input, keyframe and clipboard messages.
    pub fn handle(&mut self, msg: Message) {
        match msg {
            Message::RequestKeyframe => {
                if let Some(encoder) = &self.encoder {
                    encoder.request_keyframe();
                }
            }
            Message::ReleaseAll => {
                self.caps_on = false;
                if let Some(injector) = &mut self.injector {
                    injector.release_all();
                }
            }
            Message::ClipboardChunk(chunk) => self.clipboard.on_remote_chunk(chunk),
            other => match InputEvent::from_message(&other) {
                Some(InputEvent::Key { keycode: CAPS_LOCK, down }) => self.inject_caps_lock(down),
                Some(event) => self.inject(event),
                None => tracing::warn!(msg = ?other, "unhandled message"),
            },
        }
    }

    fn inject_caps_lock(&mut self, down: bool) {
        let (keys, on) = caps_lock_keys(self.client_os, Os::current(), down, self.caps_on);
        if keys != [down] {
            tracing::debug!(client_os = ?self.client_os, down, ?keys, on, "caps lock converted");
        }
        self.caps_on = on;
        for &down in keys {
            self.inject(InputEvent::Key { keycode: CAPS_LOCK, down });
        }
    }

    fn inject(&mut self, event: InputEvent) {
        let Some(injector) = &mut self.injector else { return };
        if let Err(e) = injector.inject(event) {
            if self.input_error_logged {
                tracing::debug!(error = %e, ?event, "input injection failed");
            } else {
                tracing::warn!(error = %e, ?event, "input injection failed");
                self.input_error_logged = true;
            }
        }
    }

    /// Releases held input, stops capture and encoding, detaches the clipboard.
    /// Input goes first: it must never depend on the other threads exiting.
    pub fn stop(&mut self) {
        if std::mem::replace(&mut self.stopped, true) {
            return;
        }
        if let Some(injector) = &mut self.injector {
            tracing::info!("releasing held keys and buttons");
            injector.release_all();
        }
        self.stop_video();
        self.clipboard.stop();
        tracing::debug!("media stopped");
    }
}

impl Media {
    fn stop_video(&mut self) {
        if let Some(mut capture) = self.capture.take() {
            capture.stop();
        }
        if let Some(mut encoder) = self.encoder.take() {
            encoder.stop();
        }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use anyhow::Result;
    use sshr_proto::{send_queue, VideoFrame, VIDEO_QUEUE_CAPACITY};

    use super::*;
    use crate::platform::{FakePlatform, FrameSource, LogClipboard};
    use crate::video::{
        prefer_hardware_factory, yuv420_len, EncodedFrame, EncoderFactory, EncoderSettings, FakeHardware, FakePicture, RawFrame,
        VideoEncoder, HARDWARE_MARK,
    };

    type Log = Arc<Mutex<Vec<&'static str>>>;

    struct RecordingInjector(Log);

    impl InputInjector for RecordingInjector {
        fn inject(&mut self, _event: InputEvent) -> Result<()> {
            Ok(())
        }
        fn release_all(&mut self) {
            self.0.lock().unwrap().push("release_all");
        }
    }

    struct RecordingCapture(Log);

    impl CaptureHandle for RecordingCapture {
        fn stop(&mut self) {
            self.0.lock().unwrap().push("capture_stop");
        }
    }

    /// Network stalled with ssh still alive: the video lane is full and the
    /// send queue stays open. Held input must still be released, and promptly.
    #[test]
    fn stop_releases_input_first_and_returns_with_full_video_lane() {
        let log = Log::default();
        let (queue, _rx) = send_queue();
        for seq in 0..VIDEO_QUEUE_CAPACITY as u64 {
            let frame = VideoFrame { seq, capture_ts_us: 0, keyframe: false, width: 2, height: 2, data: vec![0] };
            queue.try_send(Message::VideoFrame(frame)).unwrap();
        }
        let factory: EncoderFactory = Box::new(|_| panic!("no frame should be encoded"));
        let mut media = Media {
            video: None,
            capture: Some(Box::new(RecordingCapture(log.clone()))),
            encoder: Some(spawn_encoder(
                Arc::new(FrameSlot::new()),
                queue.clone(),
                StreamSettings { fps: 30, bits_per_pixel: 0.1 },
                LinkControl::new(Instant::now()),
                factory,
            )),
            injector: Some(Box::new(RecordingInjector(log.clone()))),
            clipboard: Box::new(LogClipboard),
            client_os: Os::current(),
            caps_on: false,
            input_error_logged: false,
            stopped: false,
            hardware_gate: HardwareGate::default(),
            link: LinkControl::new(Instant::now()),
        };
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        media.stop();
        assert!(start.elapsed() < Duration::from_secs(1), "stop took {:?}", start.elapsed());
        assert_eq!(*log.lock().unwrap(), vec!["release_all", "capture_stop"]);
        assert!(!queue.is_closed());
    }

    fn display(id: u32) -> DisplayInfo {
        DisplayInfo { id, width_pt: 1440, height_pt: 900, scale: 2.0 }
    }

    #[test]
    fn display_index_is_bounds_checked() {
        let displays = [display(7), display(9)];
        assert_eq!(select_display(&displays, 1).unwrap().info.id, 9);
        assert!(select_display(&displays, 2).is_err());
    }

    #[test]
    fn capture_settings_get_defaults_and_bounds() {
        let sel = select_display(&[display(1)], 0).unwrap();
        let cfg = capture_config(sel.clone(), Quality::Standard, 0);
        assert_eq!((cfg.max_width, cfg.fps), (1920, DEFAULT_FPS));
        let cfg = capture_config(sel, Quality::Original, 500);
        assert_eq!((cfg.max_width, cfg.fps), (4096, MAX_FPS));
    }

    /// Width of the next video frame in the queue.
    fn next_frame_width(rx: &sshr_proto::QueueReceiver) -> u32 {
        loop {
            match rx.recv() {
                Some(Message::VideoFrame(frame)) => return frame.width,
                Some(_) => {}
                None => panic!("queue closed before a video frame"),
            }
        }
    }

    #[test]
    fn set_video_restarts_video_at_new_resolution() {
        let platform = crate::platform::FakePlatform { width: 3000, height: 1500 };
        let displays = platform.displays().unwrap();
        let (queue, rx) = send_queue();
        let mut media = Media::start(&platform, &Hello::new(0, Quality::Standard, 30), &displays, &queue).unwrap();
        assert_eq!(next_frame_width(&rx), 1920);
        media.set_video(&platform, Quality::Original, 60, &queue);
        // Frames already queued by the previous encoder may still arrive first.
        let deadline = Instant::now() + Duration::from_secs(5);
        while next_frame_width(&rx) != 3000 {
            assert!(Instant::now() < deadline, "no frame at the new resolution");
        }
        media.stop();
    }

    /// Delivers GPU frames until capture stops.
    struct GpuSource;

    impl FrameSource for GpuSource {
        fn start(self: Box<Self>, config: &CaptureConfig, slot: Arc<FrameSlot>, _notices: Notices) -> Result<Box<dyn CaptureHandle>> {
            // Widths differ per quality, so tests can tell the streams apart.
            let (w, h) = (config.max_width / 20, 48);
            let thread_slot = slot.clone();
            std::thread::spawn(move || {
                while !thread_slot.is_closed() {
                    let picture = Arc::new(FakePicture(Some(vec![100; yuv420_len(w, h)])));
                    thread_slot.put(RawFrame::on_gpu(w, h, picture, 0).unwrap());
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            Ok(Box::new(RecordingCapture(Log::default())))
        }
    }

    /// `FakePlatform` with GPU frames and a hardware encoder.
    struct GpuPlatform {
        base: FakePlatform,
        hardware: Arc<FakeHardware>,
    }

    impl Platform for GpuPlatform {
        fn displays(&self) -> Result<Vec<DisplayInfo>> {
            self.base.displays()
        }
        fn permissions(&self) -> sshr_proto::Permissions {
            self.base.permissions()
        }
        fn frame_source(&self) -> Result<Box<dyn FrameSource>> {
            Ok(Box::new(GpuSource))
        }
        fn input_injector(&self, display: &SelectedDisplay) -> Result<Box<dyn InputInjector>> {
            self.base.input_injector(display)
        }
        fn clipboard(&self) -> Box<dyn ClipboardSync> {
            Box::new(LogClipboard)
        }
        fn encoder_factory(&self, gate: &HardwareGate) -> EncoderFactory {
            prefer_hardware_factory(gate.clone(), self.hardware.factory())
        }
    }

    /// Waits for a frame of `width` from the hardware encoder or from openh264.
    fn wait_for_frame(rx: &sshr_proto::QueueReceiver, width: u32, hardware: bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "no frame of width {width} with hardware={hardware}");
            match rx.recv() {
                Some(Message::VideoFrame(f)) if f.width == width && (f.data == [HARDWARE_MARK]) == hardware => return,
                Some(_) => {}
                None => panic!("queue closed before a video frame"),
            }
        }
    }

    #[test]
    fn hardware_failure_lasts_for_the_connection_only() {
        use std::sync::atomic::Ordering;
        let platform = GpuPlatform { base: FakePlatform::default(), hardware: Arc::default() };
        let displays = platform.displays().unwrap();
        let hello = Hello::new(0, Quality::Standard, 30);
        let (queue, rx) = send_queue();
        let mut media = Media::start(&platform, &hello, &displays, &queue).unwrap();
        wait_for_frame(&rx, 96, true);
        media.set_video(&platform, Quality::High, 30, &queue);
        wait_for_frame(&rx, 128, true);
        assert_eq!(platform.hardware.created(), 2, "a restart alone keeps hardware encoding");

        platform.hardware.fail_encode.store(true, Ordering::SeqCst);
        wait_for_frame(&rx, 128, false);
        platform.hardware.fail_encode.store(false, Ordering::SeqCst);
        media.set_video(&platform, Quality::Standard, 30, &queue);
        wait_for_frame(&rx, 96, false);
        media.set_video(&platform, Quality::High, 60, &queue);
        wait_for_frame(&rx, 128, false);
        assert_eq!(platform.hardware.created(), 3, "one restart, then no further attempt on this connection");
        media.stop();

        let (queue, rx) = send_queue();
        let _media = Media::start(&platform, &hello, &displays, &queue).unwrap();
        wait_for_frame(&rx, 96, true);
        assert_eq!(platform.hardware.created(), 4);
    }

    /// Takes the time `frame` needs on a link of `kbps` and confirms it.
    fn receive(media: &Media, queue: &SendQueue, frame: &VideoFrame, kbps: u64) {
        std::thread::sleep(Duration::from_micros(frame.data.len() as u64 * 8_000 / kbps));
        media.track_link(&frame.ack(), queue);
    }

    /// Answers the host like a client behind a link of `kbps`, until `done`
    /// returns true for a frame. That one is returned unconfirmed.
    fn serve_client(
        media: &Media,
        queue: &SendQueue,
        rx: &sshr_proto::QueueReceiver,
        kbps: u64,
        mut done: impl FnMut(&VideoFrame) -> bool,
    ) -> VideoFrame {
        loop {
            match rx.recv().expect("queue closed") {
                Message::VideoFrame(frame) => {
                    if done(&frame) {
                        return frame;
                    }
                    receive(media, queue, &frame, kbps);
                }
                Message::Ping { ts_us } => media.track_link(&Message::Pong { ts_us }, queue),
                _ => {}
            }
        }
    }

    /// A screen of 3840x2160 that always changes.
    struct BusySource;

    impl FrameSource for BusySource {
        fn start(self: Box<Self>, config: &CaptureConfig, slot: Arc<FrameSlot>, _notices: Notices) -> Result<Box<dyn CaptureHandle>> {
            let (w, h) = crate::video::output_size(3840, 2160, 1.0, config.max_width);
            let interval = Duration::from_secs(1) / config.fps;
            std::thread::spawn(move || {
                while !slot.is_closed() {
                    slot.put(RawFrame::on_gpu(w, h, Arc::new(FakePicture(None)), 0).unwrap());
                    std::thread::sleep(interval);
                }
            });
            Ok(Box::new(RecordingCapture(Log::default())))
        }
    }

    /// Settings of every encoder made.
    type Made = Arc<Mutex<Vec<EncoderSettings>>>;

    /// Outputs exactly its bitrate, beginning with its number.
    struct ExactEncoder {
        settings: EncoderSettings,
        number: u8,
    }

    impl VideoEncoder for ExactEncoder {
        fn encode(&mut self, _frame: &RawFrame, force: bool) -> Result<Option<EncodedFrame>> {
            let bytes = self.settings.bitrate / 8 / self.settings.fps;
            Ok(Some(EncodedFrame { data: vec![self.number; bytes as usize], keyframe: force }))
        }

        fn set_bitrate(&mut self, bps: u32) -> Result<()> {
            self.settings.bitrate = bps;
            Ok(())
        }
    }

    #[derive(Default)]
    struct BusyPlatform {
        base: FakePlatform,
        made: Made,
    }

    impl Platform for BusyPlatform {
        fn displays(&self) -> Result<Vec<DisplayInfo>> {
            self.base.displays()
        }
        fn permissions(&self) -> sshr_proto::Permissions {
            self.base.permissions()
        }
        fn frame_source(&self) -> Result<Box<dyn FrameSource>> {
            Ok(Box::new(BusySource))
        }
        fn input_injector(&self, display: &SelectedDisplay) -> Result<Box<dyn InputInjector>> {
            self.base.input_injector(display)
        }
        fn clipboard(&self) -> Box<dyn ClipboardSync> {
            Box::new(LogClipboard)
        }
        fn encoder_factory(&self, _gate: &HardwareGate) -> EncoderFactory {
            let made = self.made.clone();
            Box::new(move |settings| {
                let mut made = made.lock().unwrap();
                made.push(settings);
                Ok(Box::new(ExactEncoder { settings, number: made.len() as u8 }))
            })
        }
    }

    /// TC-9, and for switches TC-3: what is known about a 3 Mbps link applies
    /// to every new setting from its first frame on, which is a keyframe.
    #[test]
    fn switching_settings_keeps_the_measured_bandwidth_and_the_new_bounds() {
        const KBPS: u64 = 3_000;
        // What 90 ms of the link carry.
        const LINK_FRAME_BYTES: usize = 33_750;
        let platform = BusyPlatform::default();
        let displays = platform.displays().unwrap();
        let (queue, rx) = send_queue();
        let mut media = Media::start(&platform, &Hello::new(0, Quality::High, 30), &displays, &queue).unwrap();
        media.track_link(&Message::VideoAck { next_seq: 0 }, &queue);
        let start = Instant::now();
        let mut last = serve_client(&media, &queue, &rx, KBPS, |_| start.elapsed() > Duration::from_secs(3));
        let known = media.link.lock().target_bitrate();
        assert!((1_500_000..=2_700_000).contains(&known), "{known} bit/s before the first switch");

        let high = [(Quality::Standard, 30), (Quality::High, 30), (Quality::Original, 30)];
        for (quality, fps) in high.into_iter().chain([15, 30, 60].map(|fps| (Quality::High, fps))) {
            let old = platform.made.lock().unwrap().len() as u8;
            media.set_video(&platform, quality, fps, &queue);
            receive(&media, &queue, &last, KBPS);
            let Preset { max_width, bits_per_pixel } = preset(quality);
            let bound = crate::video::target_bitrate(max_width, max_width / 16 * 9, fps, bits_per_pixel);
            let (switched, mut frames) = (Instant::now(), 0);
            last = serve_client(&media, &queue, &rx, KBPS, |frame| {
                if frame.data[0] <= old {
                    return false;
                }
                assert_eq!(frame.keyframe, frames == 0, "{quality:?} {fps}");
                frames += 1;
                assert!(frame.width <= max_width && frame.data.len() <= LINK_FRAME_BYTES, "{frame:?}");
                let target = media.link.lock().target_bitrate();
                assert!(target <= bound && target <= 2_700_000, "{quality:?} {fps}: {target}");
                switched.elapsed() > Duration::from_secs(1)
            });
            let made = platform.made.lock().unwrap();
            assert_eq!(made.len(), usize::from(old) + 1);
            let settings = *made.last().unwrap();
            assert!(settings.fps == fps && settings.bitrate <= bound && settings.max_bitrate <= bound, "{settings:?}");
            let fps_sent = f64::from(frames) / switched.elapsed().as_secs_f64();
            println!("{quality:?} {fps}: {settings:?}, {fps_sent:.1} fps");
            assert!(fps_sent <= f64::from(fps) + 1.0);
        }
        media.stop();
    }

    /// TC-13: the limit on video in flight also holds after the change to openh264.
    #[test]
    fn video_in_flight_stays_limited_after_a_hardware_failure() {
        use std::sync::atomic::Ordering;
        let platform = GpuPlatform { base: FakePlatform::default(), hardware: Arc::default() };
        let displays = platform.displays().unwrap();
        let (queue, rx) = send_queue();
        let mut media = Media::start(&platform, &Hello::new(0, Quality::Standard, 30), &displays, &queue).unwrap();
        media.track_link(&Message::VideoAck { next_seq: 0 }, &queue);
        let mut hardware = 0;
        serve_client(&media, &queue, &rx, 1_000, |frame| {
            hardware += u32::from(frame.data == [HARDWARE_MARK]);
            if hardware == 10 {
                platform.hardware.fail_encode.store(true, Ordering::SeqCst);
            }
            let software = frame.data != [HARDWARE_MARK];
            assert!(!software || frame.keyframe, "openh264 starts with a keyframe");
            software
        });
        assert!(hardware >= 10);
        std::thread::sleep(Duration::from_millis(500));
        while let Some(msg) = rx.try_recv() {
            assert!(!matches!(msg, Message::VideoFrame(_)), "sent before the last frame was confirmed");
        }
        media.stop();
    }
}
