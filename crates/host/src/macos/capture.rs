//! ScreenCaptureKit frame source: captures one display, already scaled to the
//! output size and in NV12 (`420v`), and writes frames into the latest-frame slot.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as FORMAT_420V;
use objc2_foundation::{NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput,
    SCStreamOutputType,
};
use sshr_proto::time::now_us;

use super::frame_info::frame_info;
use super::{permissions, pixel_buffer};
use crate::platform::{CaptureConfig, CaptureHandle, FrameSource, Notices};
use crate::video::{output_size, FrameSlot};

/// How long to wait for ScreenCaptureKit's asynchronous setup calls.
const SETUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Moves ScreenCaptureKit objects between threads.
///
/// SAFETY: SCShareableContent, SCContentFilter and SCStream are documented as
/// usable from any thread (completion handlers run on arbitrary queues); this
/// wrapper is only used for those types.
struct Sendable<T>(T);
unsafe impl<T> Send for Sendable<T> {}

pub struct ScreenCaptureSource;

impl FrameSource for ScreenCaptureSource {
    fn start(self: Box<Self>, config: &CaptureConfig, slot: Arc<FrameSlot>, _notices: Notices) -> Result<Box<dyn CaptureHandle>> {
        // Without permission ScreenCaptureKit would show a system prompt; fail early instead.
        if !permissions::screen_capture_granted() {
            tracing::error!("screen recording permission not granted; capture disabled");
            bail!("screen recording permission not granted");
        }
        let info = &config.display.info;
        let (width, height) = output_size(info.width_pt, info.height_pt, info.scale, config.max_width);
        let filter = display_filter(info.id)?;
        let stream_config = stream_configuration(width, height, config.fps);
        let ctl = Arc::new(StreamCtl::default());
        let output = StreamOutput::new(OutputState { slot, ctl: ctl.clone(), format_warned: AtomicBool::new(false), stop_requested: AtomicBool::new(false) });
        let stream = start_stream(&filter.0, &stream_config, &output)?;
        *ctl.lock() = Some(Sendable(stream));
        tracing::info!(display = config.display.index, id = info.id, width, height, fps = config.fps, "screen capture started");
        Ok(Box::new(ScreenCaptureHandle { ctl, _output: Sendable(output) }))
    }
}

/// Content filter for the display with `display_id`, all windows included.
fn display_filter(display_id: u32) -> Result<Sendable<Retained<SCContentFilter>>> {
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        // SAFETY: ScreenCaptureKit passes either a valid object or null for each argument.
        let result = match unsafe { (content.as_ref(), error.as_ref()) } {
            (Some(content), _) => find_display(content, display_id),
            (None, Some(error)) => Err(anyhow!("list shareable content: {}", error.localizedDescription())),
            (None, None) => Err(anyhow!("list shareable content returned nothing")),
        };
        let _ = tx.send(result.map(Sendable));
    });
    // SAFETY: the block matches the expected signature and is retained by the callee.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    rx.recv_timeout(SETUP_TIMEOUT).context("timed out listing shareable content")?
}

fn find_display(content: &SCShareableContent, display_id: u32) -> Result<Retained<SCContentFilter>> {
    // SAFETY: plain property reads on a valid SCShareableContent / SCDisplay.
    let display = unsafe { content.displays() }
        .iter()
        .find(|d| unsafe { d.displayID() } == display_id)
        .with_context(|| format!("display id {display_id} not found by ScreenCaptureKit"))?;
    let windows = objc2_foundation::NSArray::new();
    // SAFETY: valid display and empty window list, as the initializer requires.
    Ok(unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &display, &windows) })
}

fn stream_configuration(width: u32, height: u32, fps: u32) -> Retained<SCStreamConfiguration> {
    // SAFETY: setters on a freshly created configuration with in-range values.
    unsafe {
        let config = SCStreamConfiguration::new();
        config.setWidth(width as usize);
        config.setHeight(height as usize);
        config.setPixelFormat(FORMAT_420V);
        config.setMinimumFrameInterval(CMTime::new(1, fps.max(1) as i32));
        // The controller shows its own system cursor over the picture, which
        // moves without waiting for capture, encoding and the link; a captured
        // cursor would trail it by that whole delay.
        config.setShowsCursor(false);
        config.setQueueDepth(3);
        config
    }
}

fn start_stream(
    filter: &SCContentFilter,
    config: &SCStreamConfiguration,
    output: &Retained<StreamOutput>,
) -> Result<Retained<SCStream>> {
    let queue = DispatchQueue::new("sshr.capture", None);
    // SAFETY: filter, configuration, delegate and queue are valid; the stream
    // keeps its own references to the output and delegate.
    let stream = unsafe {
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            filter,
            config,
            Some(ProtocolObject::from_ref(&**output)),
        );
        stream
            .addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&**output),
                SCStreamOutputType::Screen,
                Some(&queue),
            )
            .map_err(|e| anyhow!("add stream output: {}", e.localizedDescription()))?;
        stream
    };
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: null on success, otherwise a valid NSError.
        let _ = tx.send(unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string()));
    });
    // SAFETY: valid stream and completion block.
    unsafe { stream.startCaptureWithCompletionHandler(Some(&handler)) };
    match rx.recv_timeout(SETUP_TIMEOUT) {
        Ok(None) => Ok(stream),
        Ok(Some(e)) => Err(anyhow!("start capture: {e}")),
        Err(_) => Err(anyhow!("timed out starting capture")),
    }
}

/// Owns the running stream; shared with the output object so capture can stop
/// once the slot is closed. Taking the stream out breaks the
/// stream -> output -> ctl reference cycle.
#[derive(Default)]
struct StreamCtl {
    stream: Mutex<Option<Sendable<Retained<SCStream>>>>,
}

impl StreamCtl {
    fn lock(&self) -> MutexGuard<'_, Option<Sendable<Retained<SCStream>>>> {
        self.stream.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stops capture and waits for ScreenCaptureKit to confirm, so no frames
    /// arrive after the caller tears down. Later calls are no-ops.
    fn stop(&self) {
        let Some(Sendable(stream)) = self.lock().take() else { return };
        let (tx, rx) = mpsc::channel();
        let handler = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: null on success, otherwise a valid NSError.
            let _ = tx.send(unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string()));
        });
        // SAFETY: valid stream and completion block; the stream retains the block.
        unsafe { stream.stopCaptureWithCompletionHandler(Some(&handler)) };
        match rx.recv_timeout(SETUP_TIMEOUT) {
            Ok(None) => tracing::info!("screen capture stopped"),
            Ok(Some(e)) => tracing::warn!(error = %e, "stop capture failed"),
            Err(_) => tracing::warn!("timed out stopping capture"),
        }
    }
}

struct ScreenCaptureHandle {
    ctl: Arc<StreamCtl>,
    _output: Sendable<Retained<StreamOutput>>,
}

impl CaptureHandle for ScreenCaptureHandle {
    fn stop(&mut self) {
        self.ctl.stop();
    }
}

impl Drop for ScreenCaptureHandle {
    fn drop(&mut self) {
        self.ctl.stop();
    }
}

struct OutputState {
    slot: Arc<FrameSlot>,
    ctl: Arc<StreamCtl>,
    format_warned: AtomicBool,
    stop_requested: AtomicBool,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and this class does not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = OutputState]
    #[name = "SshrStreamOutput"]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen {
                self.on_frame(sample);
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            tracing::error!(error = %error.localizedDescription(), "screen capture stopped with error");
        }
    }
);

impl StreamOutput {
    fn new(state: OutputState) -> Retained<Self> {
        let this = Self::alloc().set_ivars(state);
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }

    fn on_frame(&self, sample: &CMSampleBuffer) {
        let state = self.ivars();
        if state.slot.is_closed() {
            if state.stop_requested.swap(true, Ordering::Relaxed) {
                return;
            }
            // Stopping from inside the delivery queue could wait on itself; hand it off.
            let ctl = state.ctl.clone();
            std::thread::spawn(move || ctl.stop());
            return;
        }
        // Only complete frames carry new content; idle, blank and other
        // status frames repeat or lack a picture.
        let info = frame_info(sample);
        if info.as_ref().is_some_and(|info| info.status != SCFrameStatus::Complete) {
            return;
        }
        // SAFETY: valid sample buffer for the duration of the callback.
        let Some(image) = (unsafe { sample.image_buffer() }) else { return };
        match pixel_buffer::to_nv12_frame(&image, now_us()) {
            Ok(mut frame) => {
                frame.minor_change = info.is_some_and(|info| info.is_minor_change(frame.width, frame.height));
                state.slot.put(frame);
            }
            Err(pixel_buffer::Error::Format(code)) => {
                if !state.format_warned.swap(true, Ordering::Relaxed) {
                    tracing::error!(format = %pixel_buffer::fourcc(code), "unexpected capture pixel format");
                }
            }
            Err(pixel_buffer::Error::Other(e)) => tracing::warn!(error = %e, "dropping captured frame"),
        }
    }
}
