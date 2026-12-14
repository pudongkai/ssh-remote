//! Per-session platform resources: capture + encoder, input injector and
//! clipboard hook, plus dispatch of client media/input messages to them.

use std::sync::Arc;

use sshr_proto::{DisplayInfo, Hello, Message, Os, Quality, SendQueue};

use sshr_clipboard::ClipboardSync;

use crate::input_common::{caps_lock_keys, CAPS_LOCK};
use crate::platform::{CaptureConfig, CaptureHandle, InputEvent, InputInjector, Notices, Platform, SelectedDisplay};
use crate::video::{spawn_encoder, EncoderHandle, FrameSlot};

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
        let encoder = spawn_encoder(slot.clone(), queue.clone(), config.fps, platform.encoder_factory(preset(quality).bits_per_pixel));
        match platform.frame_source().and_then(|source| source.start(&config, slot, Notices::new(queue.clone()))) {
            Ok(capture) => {
                tracing::info!(display = config.display.index, ?quality, max_width = config.max_width, fps = config.fps, "video started");
                self.capture = Some(capture);
                self.encoder = Some(encoder);
            }
            Err(e) => tracing::error!(error = %e, "capture unavailable; video disabled"),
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
    use std::time::{Duration, Instant};

    use anyhow::Result;
    use sshr_proto::{send_queue, VideoFrame, VIDEO_QUEUE_CAPACITY};

    use super::*;
    use crate::platform::LogClipboard;
    use crate::video::EncoderFactory;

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
        let factory: EncoderFactory = Box::new(|_, _, _| panic!("no frame should be encoded"));
        let mut media = Media {
            video: None,
            capture: Some(Box::new(RecordingCapture(log.clone()))),
            encoder: Some(spawn_encoder(Arc::new(FrameSlot::new()), queue.clone(), 30, factory)),
            injector: Some(Box::new(RecordingInjector(log.clone()))),
            clipboard: Box::new(LogClipboard),
            client_os: Os::current(),
            caps_on: false,
            input_error_logged: false,
            stopped: false,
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
}
