//! DXGI Desktop Duplication frame source. One thread per capture duplicates
//! the selected output, copies new frames into a CPU-readable texture,
//! converts them (`convert.rs`) and writes them into the latest-frame slot.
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
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter1, IDXGIOutput, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_MOVE_RECT,
};

use super::convert::{bgra_to_i420, Bgra, Rotation};
use super::desktop::InputDesktop;
use super::displays;
use super::session::SessionState;
use crate::platform::{CaptureConfig, CaptureHandle, FrameSource, Notices};
use crate::video::{is_minor_change, output_size, FrameSlot, RawFrame};

/// Wait before the first rebuild after a failure; doubled per further failure.
const FIRST_RETRY: Duration = Duration::from_millis(200);
const MAX_RETRY: Duration = Duration::from_secs(2);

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
            last_frame: None,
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
    last_frame: Option<Instant>,
}

impl Worker {
    fn run(mut self) {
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
        if let Some(left) = self.last_frame.and_then(|t| self.interval.checked_sub(t.elapsed())) {
            if !left.is_zero() && !self.pause(left) {
                return Ok(());
            }
        }
        let timeout_ms = self.interval.as_millis().clamp(1, 1000) as u32;
        if let Some(frame) = dup.next_frame(timeout_ms)? {
            self.slot.put(frame);
            self.last_frame = Some(Instant::now());
        }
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

/// CPU-readable copy target matching the desktop texture.
struct Staging {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
}

/// One output's duplication and the D3D11 device it runs on.
struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    rotation: Rotation,
    max_width: u32,
    staging: Option<Staging>,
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
                Ok((device3d, context, duplication, method)) => {
                    // SAFETY: valid duplication.
                    let desc = unsafe { duplication.GetDesc() };
                    let rotation = displays::rotation(desc.Rotation);
                    let (w, h) = (desc.ModeDesc.Width, desc.ModeDesc.Height);
                    let gpu = displays::adapter_name(&adapter);
                    let (mode, degrees) = (format!("{w}x{h}"), rotation.degrees());
                    tracing::info!(device, adapter = %gpu, method, mode, rotation = degrees, "duplication ready");
                    return Ok(Duplication { device: device3d, context, duplication, rotation, max_width, staging: None });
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

    /// The next frame with a new picture; `None` on timeout or cursor-only updates.
    fn next_frame(&mut self, timeout_ms: u32) -> Result<Option<RawFrame>, Failure> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: valid out-pointers; a successfully acquired frame is released below.
        match unsafe { self.duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(()) => {}
        }
        let captured_at = now_us();
        // LastPresentTime stays 0 when only the pointer moved.
        let copied = match (&resource, info.LastPresentTime) {
            (Some(resource), t) if t != 0 => self.copy_out(&info, resource).map(Some),
            _ => Ok(None),
        };
        // SAFETY: a frame is held since AcquireNextFrame succeeded.
        let released = unsafe { self.duplication.ReleaseFrame() };
        let copied = copied?;
        released?;
        let Some(dirty_area) = copied else { return Ok(None) };
        let mut frame = self.read_staging()?;
        let staging = self.staging.as_ref().expect("staging texture exists after a copy");
        frame.capture_ts_us = captured_at;
        frame.minor_change = is_minor_change(dirty_area, staging.width, staging.height);
        Ok(Some(frame))
    }

    /// Copies the desktop image into the staging texture; returns the changed
    /// area, `None` when unknown.
    fn copy_out(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, resource: &IDXGIResource) -> Result<Option<f64>, Failure> {
        let texture: ID3D11Texture2D = resource.cast()?;
        let staging = self.staging_for(&texture)?;
        // SAFETY: both textures belong to this device and have the same size and format.
        unsafe { self.context.CopyResource(&staging, &texture) };
        Ok(self.changed_area(info.TotalMetadataBufferSize))
    }

    /// The staging texture, recreated when the desktop size changes.
    fn staging_for(&mut self, texture: &ID3D11Texture2D) -> Result<ID3D11Texture2D, Failure> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid texture and out-pointer.
        unsafe { texture.GetDesc(&mut desc) };
        if let Some(staging) = self.staging.as_ref().filter(|s| (s.width, s.height) == (desc.Width, desc.Height)) {
            return Ok(staging.texture.clone());
        }
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(Failure::Other(format!("desktop format {:?} is not BGRA", desc.Format)));
        }
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut created = None;
        // SAFETY: valid description and out-pointer.
        unsafe { self.device.CreateTexture2D(&staging_desc, None, Some(&mut created)) }?;
        let texture = created.ok_or_else(|| Failure::Other("CreateTexture2D returned no texture".into()))?;
        let (w, h) = self.rotation.upright_size(desc.Width, desc.Height);
        let (out_w, out_h) = output_size(w, h, 1.0, self.max_width);
        let (desktop, output) = (format!("{w}x{h}"), format!("{out_w}x{out_h}"));
        tracing::info!(desktop, output, rotation = self.rotation.degrees(), "capture size set");
        self.staging = Some(Staging { texture: texture.clone(), width: desc.Width, height: desc.Height });
        Ok(texture)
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
        let staging = self.staging.as_ref().ok_or_else(|| Failure::Other("no staging texture".into()))?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: CPU-readable staging texture of this device.
        unsafe { self.context.Map(&staging.texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }?;
        let converted = self.convert(&mapped, staging);
        // SAFETY: mapped above; `converted` holds no reference into the mapping.
        unsafe { self.context.Unmap(&staging.texture, 0) };
        converted.map_err(|e| Failure::Other(format!("{e:#}")))
    }

    fn convert(&self, mapped: &D3D11_MAPPED_SUBRESOURCE, staging: &Staging) -> anyhow::Result<RawFrame> {
        anyhow::ensure!(!mapped.pData.is_null(), "mapped texture has no data");
        let (w, h) = (staging.width, staging.height);
        let stride = mapped.RowPitch as usize;
        let len = stride * (h as usize).saturating_sub(1) + w as usize * 4;
        // SAFETY: the mapping holds `h` rows `RowPitch` bytes apart and stays
        // valid until Unmap, after this function returns.
        let data = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, len) };
        let (upright_w, upright_h) = self.rotation.upright_size(w, h);
        let (out_w, out_h) = output_size(upright_w, upright_h, 1.0, self.max_width);
        bgra_to_i420(Bgra::new(data, stride, w, h)?, self.rotation, out_w, out_h)
    }
}

type Opened = (ID3D11Device, ID3D11DeviceContext, IDXGIOutputDuplication, &'static str);

/// A D3D11 device on `adapter` and a duplication of `output` on it.
fn duplicate_on(adapter: &IDXGIAdapter1, output: &IDXGIOutput) -> windows::core::Result<Opened> {
    let (mut device, mut context) = (None, None);
    // SAFETY: valid adapter (so the driver type must be UNKNOWN) and out-pointers.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_FLAG(0),
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }?;
    let (Some(device), Some(context)) = (device, context) else { return Err(E_FAIL.into()) };
    let (duplication, method) = duplicate(output, &device)?;
    Ok((device, context, duplication, method))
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
