//! DXGI Desktop Duplication frame source. One thread per capture duplicates
//! the selected output, converts new frames to the output size on the graphics
//! card (`gpu`) and writes them into the latest-frame slot. When the card
//! cannot do that, frames go through a CPU-readable texture and `convert.rs`.
//! Lost duplications (mode change, full-screen program, desktop switch) are
//! rebuilt, waiting longer after each failure. Before each build the thread
//! moves to the input desktop (`desktop.rs`), so a host running as SYSTEM
//! shows the lock screen and UAC prompts; a host running as the user cannot
//! open them, and the client gets `CaptureBlocked`, then `CaptureResumed`.
//! The cursor is not drawn: the client shows its own.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Context;
use sshr_proto::time::now_us;
use sshr_proto::NoticeKind;
use windows::core::Interface;
use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, D3D11_CREATE_DEVICE_FLAG,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter1, IDXGIOutput, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_MOVE_RECT,
};

use super::convert::{bgra_to_i420, Bgra, Rotation};
use super::desktop::InputDesktop;
use super::displays;
use super::gpu::{self, create_texture, texture_desc, Converter, GpuStage};
use super::session::SessionState;
use super::timer::FineTimer;
use crate::platform::{CaptureConfig, CaptureHandle, FrameSource, Notices};
use crate::video::{is_minor_change, next_due, output_size, FrameSlot, RawFrame};

/// Wait before the first rebuild after a failure; doubled per further failure.
const FIRST_RETRY: Duration = Duration::from_millis(200);
const MAX_RETRY: Duration = Duration::from_secs(2);
/// How often a new desktop image is looked for.
const POLL: Duration = Duration::from_millis(2);
/// Devices lost in a row while converting before the CPU takes over.
const MAX_LOST_DEVICES: u32 = 3;

pub struct DuplicationSource;

impl FrameSource for DuplicationSource {
    fn start(
        self: Box<Self>,
        config: &CaptureConfig,
        slot: Arc<FrameSlot>,
        notices: Notices,
    ) -> anyhow::Result<Box<dyn CaptureHandle>> {
        let index = config.display.index;
        let monitor = displays::monitor_at(index).with_context(|| format!("display {index} not found"))?;
        let (stop_tx, stop_rx) = mpsc::channel();
        let worker = Worker {
            device: monitor.device.clone(),
            max_width: config.max_width,
            interval: Duration::from_secs(1) / config.fps.max(1),
            slot,
            notices,
            stop: stop_rx,
            blocked: false,
            off_console_logged: false,
            failures: 0,
            due: None,
            gpu: GpuUse::default(),
        };
        let thread = thread::Builder::new()
            .name("dxgi-capture".into())
            .spawn(move || worker.run())
            .context("spawn capture thread")?;
        let (fps, max_width) = (config.fps, config.max_width);
        tracing::info!(display = index, device = %monitor.device, fps, max_width, "desktop duplication started");
        Ok(Box::new(DuplicationHandle { stop: Some(stop_tx), thread: Some(thread) }))
    }
}

struct DuplicationHandle {
    /// Dropping it wakes and stops the capture thread.
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl CaptureHandle for DuplicationHandle {
    fn stop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
            tracing::info!("desktop duplication stopped");
        }
    }
}

impl Drop for DuplicationHandle {
    fn drop(&mut self) {
        CaptureHandle::stop(self);
    }
}

/// Why the duplication was dropped.
#[derive(Debug)]
enum Failure {
    /// Mode change, full-screen program or desktop switch.
    AccessLost,
    /// A secure desktop (lock screen, UAC prompt) is shown.
    AccessDenied,
    /// The monitor is no longer attached to the desktop.
    OutputMissing,
    Other(String),
}

impl From<windows::core::Error> for Failure {
    fn from(e: windows::core::Error) -> Self {
        match e.code() {
            DXGI_ERROR_ACCESS_LOST => Failure::AccessLost,
            E_ACCESSDENIED => Failure::AccessDenied,
            _ => Failure::Other(e.to_string()),
        }
    }
}

/// State of the capture thread.
struct Worker {
    device: String,
    max_width: u32,
    /// Shortest time between two frames.
    interval: Duration,
    slot: Arc<FrameSlot>,
    notices: Notices,
    stop: Receiver<()>,
    /// The client was told capture is blocked.
    blocked: bool,
    /// Access denied outside the console session was logged.
    off_console_logged: bool,
    /// Failures since the last success.
    failures: u32,
    /// When the next frame may be taken; `None` before the first.
    due: Option<Instant>,
    gpu: GpuUse,
}

impl Worker {
    fn run(mut self) {
        let _timer = FineTimer::start();
        if gpu::disabled_stage() == Some(GpuStage::Convert) {
            self.gpu.turn_off("turned off by SSHR_DISABLE_GPU");
        }
        let mut desktop = InputDesktop::for_current_thread();
        let mut duplication: Option<Duplication> = None;
        while self.keep_running() {
            let result = match duplication.as_mut() {
                Some(dup) => self.capture_once(dup),
                None => self.open(&mut desktop).map(|dup| duplication = Some(dup)),
            };
            match result {
                Ok(()) => self.failures = 0,
                Err(failure) => {
                    duplication = None;
                    self.failures += 1;
                    self.report(&failure);
                    if !self.pause(retry_delay(self.failures)) {
                        break;
                    }
                }
            }
        }
        tracing::debug!(device = %self.device, "capture thread exiting");
    }

    fn keep_running(&self) -> bool {
        !self.slot.is_closed() && matches!(self.stop.try_recv(), Err(TryRecvError::Empty))
    }

    /// Sleeps for `duration`; false when capture is stopping.
    fn pause(&self, duration: Duration) -> bool {
        matches!(self.stop.recv_timeout(duration), Err(RecvTimeoutError::Timeout)) && !self.slot.is_closed()
    }

    /// Builds the duplication on the input desktop. When that desktop cannot
    /// be opened (a secure desktop while running as the user) the thread
    /// stays where it is and the build reports access denied as before.
    fn open(&mut self, desktop: &mut InputDesktop) -> Result<Duplication, Failure> {
        let _ = desktop.attach();
        let dup = Duplication::open(&self.device, self.max_width)?;
        self.set_blocked(false);
        Ok(dup)
    }

    /// Waits out the frame interval, then delivers the next changed frame, if any.
    fn capture_once(&mut self, dup: &mut Duplication) -> Result<(), Failure> {
        let wait = self.due.map(|due| due.saturating_duration_since(Instant::now())).unwrap_or_default();
        if !wait.is_zero() && !self.pause(wait) {
            return Ok(());
        }
        let Some((frame, started)) = dup.next_frame(&mut self.gpu)? else {
            self.pause(POLL);
            return Ok(());
        };
        // CPU conversion may take longer than an interval; counting from its
        // end leaves the processor some idle time.
        self.due = Some(match frame.gpu {
            Some(_) => next_due(self.due.unwrap_or(started), started, self.interval),
            None => Instant::now() + self.interval,
        });
        self.slot.put(frame);
        Ok(())
    }

    /// Logs a failure; repeated failures of the same kind go to debug.
    fn report(&mut self, failure: &Failure) {
        let first = self.failures == 1;
        match failure {
            Failure::AccessLost => {
                let device = &self.device;
                tracing::info!(device, "duplication lost (mode change, full-screen program or desktop switch); rebuilding")
            }
            Failure::AccessDenied => self.access_denied(),
            Failure::OutputMissing if first => tracing::warn!(device = %self.device, "display not attached; waiting for it"),
            Failure::Other(e) if first => tracing::warn!(device = %self.device, error = %e, "desktop duplication failed; retrying"),
            Failure::OutputMissing | Failure::Other(_) => {
                tracing::debug!(device = %self.device, ?failure, failures = self.failures, "desktop duplication still failing")
            }
        }
    }

    /// Access is denied on the lock screen or a UAC prompt, which the client
    /// is told about, and also when this process is not in the console
    /// session (session 0, remote desktop, a background user), which no
    /// notice can fix, so that is only logged.
    fn access_denied(&mut self) {
        let session = SessionState::current();
        if !session.on_console() {
            if !std::mem::replace(&mut self.off_console_logged, true) {
                tracing::warn!(device = %self.device, ?session, "capture denied: not in the active console session; waiting");
            }
            return;
        }
        tracing::debug!(device = %self.device, "secure desktop shown (lock screen or UAC prompt); waiting");
        self.set_blocked(true);
    }

    /// Tells the client when capture becomes blocked or works again.
    fn set_blocked(&mut self, blocked: bool) {
        if self.blocked == blocked {
            return;
        }
        self.blocked = blocked;
        if blocked {
            tracing::info!("lock screen or UAC prompt: capture paused until the normal desktop returns");
            self.notices.send(NoticeKind::CaptureBlocked);
        } else {
            tracing::info!("normal desktop back: capture resumed");
            self.notices.send(NoticeKind::CaptureResumed);
        }
    }
}

/// 200 ms after the first failure, doubling up to 2 s.
fn retry_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(4);
    (FIRST_RETRY * (1 << doublings)).min(MAX_RETRY)
}

/// Whether this capture converts on the GPU. Kept across rebuilds, so a
/// broken conversion cannot cause endless ones.
#[derive(Default)]
struct GpuUse {
    off: bool,
    /// Devices lost while converting since the last converted frame.
    lost_devices: u32,
}

impl GpuUse {
    /// Switches this capture to CPU conversion for good.
    fn turn_off(&mut self, reason: &str) {
        if !std::mem::replace(&mut self.off, true) {
            tracing::warn!(reason, "GPU conversion not used, converting frames on the CPU");
        }
    }
}

/// How desktop images are converted.
enum Target {
    Gpu(Converter),
    /// Through this CPU-readable texture.
    Cpu(ID3D11Texture2D),
}

/// What became of a desktop image while its texture was held.
enum Taken {
    Converted(RawFrame),
    /// Copied to the staging texture, to be converted after the release.
    Staged,
}

/// One output's duplication and the D3D11 device it runs on.
struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// The device can convert on the GPU.
    video: bool,
    duplication: IDXGIOutputDuplication,
    rotation: Rotation,
    max_width: u32,
    /// Made for the size of the desktop texture.
    target: Option<(Target, u32, u32)>,
}

impl Duplication {
    /// Duplicates the output named `device`, on its own adapter first.
    /// `DXGI_ERROR_UNSUPPORTED` (hybrid graphics, process on the other GPU)
    /// moves on to the next adapter.
    fn open(device: &str, max_width: u32) -> Result<Self, Failure> {
        let outputs = displays::outputs()?;
        let target = outputs.iter().find(|o| o.monitor.device == device).ok_or(Failure::OutputMissing)?;
        let others = displays::adapters()?.into_iter().enumerate().filter(|(i, _)| *i != target.adapter_index).map(|(_, a)| a);
        for adapter in std::iter::once(target.adapter.clone()).chain(others) {
            match duplicate_on(&adapter, &target.output) {
                Ok((created, duplication, method)) => {
                    // SAFETY: valid duplication.
                    let desc = unsafe { duplication.GetDesc() };
                    let rotation = displays::rotation(desc.Rotation);
                    let (w, h) = (desc.ModeDesc.Width, desc.ModeDesc.Height);
                    let gpu = displays::adapter_name(&adapter);
                    let (mode, degrees) = (format!("{w}x{h}"), rotation.degrees());
                    tracing::info!(device, adapter = %gpu, method, mode, rotation = degrees, "duplication ready");
                    let CreatedDevice { device, context, video_error } = created;
                    if let Some(error) = &video_error {
                        tracing::warn!(%error, "no video support on this device, converting frames on the CPU");
                    }
                    let video = video_error.is_none();
                    return Ok(Duplication { device, context, video, duplication, rotation, max_width, target: None });
                }
                Err(e) if e.code() == DXGI_ERROR_UNSUPPORTED => tracing::warn!(
                    device,
                    adapter = %displays::adapter_name(&adapter),
                    "duplication unsupported on this adapter; trying the next one. On hybrid-graphics laptops, set this \
                     program to the power-saving GPU in Windows graphics settings"
                ),
                Err(e) => return Err(e.into()),
            }
        }
        Err(Failure::Other("duplication unsupported on every adapter".into()))
    }

    /// The next frame with a new picture and when it arrived; `None` when
    /// there is none yet or only the cursor moved.
    fn next_frame(&mut self, gpu: &mut GpuUse) -> Result<Option<(RawFrame, Instant)>, Failure> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // Never waits: AcquireNextFrame holds the device's lock while it does,
        // which keeps the encoder thread from the device.
        // SAFETY: valid out-pointers; a successfully acquired frame is released below.
        match unsafe { self.duplication.AcquireNextFrame(0, &mut info, &mut resource) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(()) => {}
        }
        let (captured_at, started) = (now_us(), Instant::now());
        // LastPresentTime stays 0 when only the pointer moved.
        let taken = match (&resource, info.LastPresentTime) {
            (Some(resource), t) if t != 0 => self.take_image(&info, resource, gpu).map(Some),
            _ => Ok(None),
        };
        // SAFETY: a frame is held since AcquireNextFrame succeeded.
        let released = unsafe { self.duplication.ReleaseFrame() };
        let taken = taken?;
        released?;
        let Some((image, minor_change)) = taken else { return Ok(None) };
        let mut frame = match image {
            Taken::Converted(frame) => frame,
            Taken::Staged => self.read_staging()?,
        };
        frame.capture_ts_us = captured_at;
        frame.minor_change = minor_change;
        Ok(Some((frame, started)))
    }

    /// Converts or copies the held desktop image; also returns whether only a
    /// small part of it changed.
    fn take_image(
        &mut self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: &IDXGIResource,
        gpu: &mut GpuUse,
    ) -> Result<(Taken, bool), Failure> {
        let texture: ID3D11Texture2D = resource.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid texture and out-pointer.
        unsafe { texture.GetDesc(&mut desc) };
        let (w, h) = (desc.Width, desc.Height);
        if !matches!(self.target, Some((_, tw, th)) if (tw, th) == (w, h)) {
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(Failure::Other(format!("desktop format {:?} is not BGRA", desc.Format)));
            }
            self.target = Some((self.new_target(w, h, gpu)?, w, h));
        }
        let taken = match self.convert_on_gpu(&texture, gpu)? {
            Some(frame) => Taken::Converted(frame),
            None => {
                let Some((Target::Cpu(staging), _, _)) = &self.target else { return Err(Failure::Other("no staging texture".into())) };
                // SAFETY: both textures belong to this device and have the same size and format.
                unsafe { self.context.CopyResource(staging, &texture) };
                Taken::Staged
            }
        };
        Ok((taken, is_minor_change(self.changed_area(info.TotalMetadataBufferSize), w, h)))
    }

    /// `None` when the CPU has to convert, also from now on if the GPU just
    /// failed on this image.
    fn convert_on_gpu(&mut self, texture: &ID3D11Texture2D, gpu: &mut GpuUse) -> Result<Option<RawFrame>, Failure> {
        let Some((Target::Gpu(converter), w, h)) = &mut self.target else { return Ok(None) };
        let (w, h) = (*w, *h);
        match converter.convert(texture) {
            Ok(picture) => {
                gpu.lost_devices = 0;
                let (out_w, out_h) = self.output_for(w, h);
                RawFrame::on_gpu(out_w, out_h, picture, 0).map(Some).map_err(|e| Failure::Other(format!("{e:#}")))
            }
            Err(e) => {
                self.gpu_failed(&e, gpu)?;
                self.target = Some((Target::Cpu(self.staging(w, h)?), w, h));
                Ok(None)
            }
        }
    }

    /// A target for desktop textures of `w x h`, on the GPU if possible.
    fn new_target(&self, w: u32, h: u32, gpu: &mut GpuUse) -> Result<Target, Failure> {
        let output = self.output_for(w, h);
        let mut target = None;
        if self.video && !gpu.off {
            match Converter::new(&self.device, (w, h), self.rotation, output) {
                Ok(converter) => target = Some(Target::Gpu(converter)),
                Err(e) => self.gpu_failed(&e, gpu)?,
            }
        }
        let target = match target {
            Some(target) => target,
            None => Target::Cpu(self.staging(w, h)?),
        };
        let convert = if matches!(target, Target::Gpu(_)) { "gpu" } else { "cpu" };
        let (upright_w, upright_h) = self.rotation.upright_size(w, h);
        let (desktop, output) = (format!("{upright_w}x{upright_h}"), format!("{}x{}", output.0, output.1));
        tracing::info!(desktop, output, rotation = self.rotation.degrees(), convert, "capture size set");
        Ok(target)
    }

    /// Output size for desktop textures of `w x h`.
    fn output_for(&self, w: u32, h: u32) -> (u32, u32) {
        let (upright_w, upright_h) = self.rotation.upright_size(w, h);
        output_size(upright_w, upright_h, 1.0, self.max_width)
    }

    fn staging(&self, w: u32, h: u32) -> Result<ID3D11Texture2D, Failure> {
        Ok(create_texture(&self.device, &texture_desc(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_USAGE_STAGING, 0))?)
    }

    /// A lost device is rebuilt and may convert on the GPU again, unless the
    /// conversion keeps losing it; after any other error this capture converts
    /// on the CPU.
    fn gpu_failed(&self, error: &anyhow::Error, gpu: &mut GpuUse) -> Result<(), Failure> {
        // SAFETY: valid device.
        if let Err(removed) = unsafe { self.device.GetDeviceRemovedReason() } {
            gpu.lost_devices += 1;
            if gpu.lost_devices >= MAX_LOST_DEVICES {
                gpu.turn_off(&format!("conversion lost the graphics device {} times: {removed}", gpu.lost_devices));
            }
            return Err(Failure::Other(format!("graphics device lost: {removed}")));
        }
        gpu.turn_off(&format!("{error:#}"));
        Ok(())
    }

    /// Total area of dirty and moved rectangles; `None` when DXGI gives none.
    fn changed_area(&self, metadata_bytes: u32) -> Option<f64> {
        if metadata_bytes == 0 {
            return None;
        }
        let mut dirty = vec![RECT::default(); metadata_bytes as usize / size_of::<RECT>() + 1];
        let mut used = 0;
        // SAFETY: the buffer holds `dirty.len()` rects; a frame is held.
        unsafe { self.duplication.GetFrameDirtyRects(byte_len(&dirty), dirty.as_mut_ptr(), &mut used) }.ok()?;
        dirty.truncate(used as usize / size_of::<RECT>());
        let mut moves = vec![DXGI_OUTDUPL_MOVE_RECT::default(); metadata_bytes as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>() + 1];
        let mut used = 0;
        // SAFETY: as above.
        unsafe { self.duplication.GetFrameMoveRects(byte_len(&moves), moves.as_mut_ptr(), &mut used) }.ok()?;
        moves.truncate(used as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>());
        Some(dirty.iter().chain(moves.iter().map(|m| &m.DestinationRect)).map(rect_area).sum())
    }

    /// Maps the staging texture and converts it to an output-size I420 frame.
    fn read_staging(&self) -> Result<RawFrame, Failure> {
        let Some((Target::Cpu(staging), w, h)) = &self.target else { return Err(Failure::Other("no staging texture".into())) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: CPU-readable staging texture of this device.
        unsafe { self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }?;
        let converted = self.convert_mapped(&mapped, *w, *h);
        // SAFETY: mapped above; `converted` holds no reference into the mapping.
        unsafe { self.context.Unmap(staging, 0) };
        converted.map_err(|e| Failure::Other(format!("{e:#}")))
    }

    fn convert_mapped(&self, mapped: &D3D11_MAPPED_SUBRESOURCE, w: u32, h: u32) -> anyhow::Result<RawFrame> {
        anyhow::ensure!(!mapped.pData.is_null(), "mapped texture has no data");
        let stride = mapped.RowPitch as usize;
        let len = stride * (h as usize).saturating_sub(1) + w as usize * 4;
        // SAFETY: the mapping holds `h` rows `RowPitch` bytes apart and stays
        // valid until Unmap, after this function returns.
        let data = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, len) };
        let (out_w, out_h) = self.output_for(w, h);
        bgra_to_i420(Bgra::new(data, stride, w, h)?, self.rotation, out_w, out_h)
    }
}

type Opened = (CreatedDevice, IDXGIOutputDuplication, &'static str);

pub(super) struct CreatedDevice {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    /// Why the device cannot be used for GPU conversion and encoding.
    pub video_error: Option<String>,
}

/// A D3D11 device on `adapter` and a duplication of `output` on it.
fn duplicate_on(adapter: &IDXGIAdapter1, output: &IDXGIOutput) -> windows::core::Result<Opened> {
    let created = create_device(adapter)?;
    let (duplication, method) = duplicate(output, &created.device)?;
    Ok((created, duplication, method))
}

/// A device for video work that several threads may use, or a plain one where
/// that is not supported.
pub(super) fn create_device(adapter: &IDXGIAdapter1) -> windows::core::Result<CreatedDevice> {
    let video = create_device_with(adapter, D3D11_CREATE_DEVICE_VIDEO_SUPPORT).and_then(|(device, context)| {
        let multithread: ID3D11Multithread = device.cast()?;
        // SAFETY: valid device; returns the previous setting.
        let _ = unsafe { multithread.SetMultithreadProtected(true) };
        Ok(CreatedDevice { device, context, video_error: None })
    });
    video.or_else(|e| {
        let (device, context) = create_device_with(adapter, D3D11_CREATE_DEVICE_FLAG(0))?;
        Ok(CreatedDevice { device, context, video_error: Some(e.to_string()) })
    })
}

fn create_device_with(
    adapter: &IDXGIAdapter1,
    flags: D3D11_CREATE_DEVICE_FLAG,
) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    // SAFETY: valid adapter (so the driver type must be UNKNOWN) and out-pointers.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }?;
    device.zip(context).ok_or_else(|| E_FAIL.into())
}

/// `DuplicateOutput1` asks for 8-bit BGRA even on HDR monitors; older
/// systems only have `DuplicateOutput`.
fn duplicate(output: &IDXGIOutput, device: &ID3D11Device) -> windows::core::Result<(IDXGIOutputDuplication, &'static str)> {
    if let Ok(output5) = output.cast::<IDXGIOutput5>() {
        // SAFETY: valid output and device; the process is per-monitor DPI aware (`dpi.rs`).
        match unsafe { output5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) } {
            Ok(dup) => return Ok((dup, "DuplicateOutput1")),
            Err(e) => tracing::debug!(error = %e, "DuplicateOutput1 failed; trying DuplicateOutput"),
        }
    }
    let output1: IDXGIOutput1 = output.cast()?;
    // SAFETY: valid output and device.
    unsafe { output1.DuplicateOutput(device) }.map(|dup| (dup, "DuplicateOutput"))
}

fn byte_len<T>(buf: &[T]) -> u32 {
    std::mem::size_of_val(buf) as u32
}

fn rect_area(r: &RECT) -> f64 {
    f64::from((r.right - r.left).max(0)) * f64::from((r.bottom - r.top).max(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::{target_bitrate, EncoderSettings, SlotWait};
    use crate::windows::mf::hardware_encoder;

    /// Waiting for the next desktop image must not keep the encoder, which
    /// works on the same device, from it.
    #[test]
    fn encoding_is_not_held_up_while_the_screen_is_static() {
        let Some(monitor) = displays::monitor_at(0) else {
            eprintln!("skipping: no display");
            return;
        };
        let slot = Arc::new(FrameSlot::new());
        let (stop, stop_rx) = mpsc::channel();
        let worker = Worker {
            device: monitor.device,
            max_width: 2560,
            interval: Duration::from_millis(33),
            slot: slot.clone(),
            notices: Notices::new(sshr_proto::send_queue().0),
            stop: stop_rx,
            blocked: false,
            off_console_logged: false,
            failures: 0,
            due: None,
            gpu: GpuUse::default(),
        };
        let thread = thread::spawn(move || worker.run());
        let slowest = match slot.take_timeout(Duration::from_secs(5)) {
            SlotWait::Frame(frame) => slowest_encode(&frame),
            _ => None,
        };
        drop(stop);
        thread.join().unwrap();
        match slowest {
            Some(slowest) => assert!(slowest < Duration::from_millis(200), "slowest frame took {slowest:?}"),
            None => eprintln!("skipping: no desktop image in graphics memory or no hardware encoder"),
        }
    }

    /// Encodes `frame` now and then, as a mostly static screen does.
    fn slowest_encode(frame: &RawFrame) -> Option<Duration> {
        let (width, height, fps) = (frame.width, frame.height, 30);
        let bitrate = target_bitrate(width, height, fps, 0.15);
        let settings = EncoderSettings { width, height, fps, bitrate, max_bitrate: bitrate };
        let mut encoder = hardware_encoder(frame, settings).ok()?.encoder;
        // The first frame includes the driver's setup.
        encoder.encode(frame, true).unwrap();
        (0..10).map(|_| {
            thread::sleep(Duration::from_millis(300));
            let start = Instant::now();
            assert!(encoder.encode(frame, false).unwrap().is_some(), "no output in time");
            start.elapsed()
        }).max()
    }
}
