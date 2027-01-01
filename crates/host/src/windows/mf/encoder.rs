//! `MfEncoder`: the graphics card's H.264 encoder, fed with the textures
//! capture produced on the same device.

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use sshr_proto::win_str::from_wide;
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Variant::VARIANT;

use super::api::MediaFoundation;
use super::sample::{input_sample, texture_of};
use crate::video::{
    has_idr, profile_and_level, AsyncEncoder, EncodedFrame, EncoderSettings, Event, FrameLoop, GpuPicture, HardwareEncoder, Output,
    ParameterSets, RawFrame, VideoEncoder, ENCODER_GOP_FRAMES,
};
use crate::windows::gpu::{disabled_stage, GpuStage};
use crate::windows::timer::FineTimer;

/// 100 ns units per second, Media Foundation's clock.
const TICKS: i64 = 10_000_000;
const STATS_INTERVAL: Duration = Duration::from_secs(10);
/// Tried in this order; the client's decoder promises the first.
const PROFILES: [eAVEncH264VProfile; 3] = [eAVEncH264VProfile_ConstrainedBase, eAVEncH264VProfile_Base, eAVEncH264VProfile_Main];
/// `profile_idc` of Baseline, Main and High, which the client can decode.
const DECODABLE_PROFILES: [u8; 3] = [66, 77, 100];
/// Finest quantizer allowed. A variable bitrate saves up what a quiet screen
/// does not use and then spends it on ever finer quantizers, until even
/// unchanged text is coded again in every frame. At this value text already
/// looks sharp and unchanged blocks are skipped.
const MIN_QP: u32 = 18;
/// Rate control buffer on slow links, in bytes per pixel. Small enough to keep
/// single frames from growing far beyond the average, but with room for any
/// frame: an encoder stops for good on one that exceeds the buffer, and even the
/// coarsest keyframe of a noisy picture takes more than half of this.
const BUFFER_BYTES_PER_PIXEL: f64 = 0.07;
/// Average frames that have to fit in that buffer. Intel's encoder stops for good
/// when a running stream gets a bitrate at which fewer than about two do.
const BUFFER_FRAMES: f64 = 2.5;
/// Keyframe interval for encoders that reject `ENCODER_GOP_FRAMES`.
const FALLBACK_GOP_SECONDS: u32 = 10;

/// Hardware encoder for the stream starting with `frame`.
pub fn hardware_encoder(frame: &RawFrame, settings: EncoderSettings) -> Result<HardwareEncoder> {
    if disabled_stage() == Some(GpuStage::Encoder) {
        bail!("turned off by SSHR_DISABLE_GPU");
    }
    let picture = frame.gpu.as_ref().context("frame is not in graphics memory")?;
    let encoder = MfEncoder::new(texture_of(picture)?.device(), settings)?;
    let (name, adapter) = (encoder.stream()?.name.clone(), encoder.stream()?.adapter.clone());
    Ok(HardwareEncoder { encoder: Box::new(encoder), name, adapter })
}

struct MfEncoder {
    /// With the latest bitrate, for streams on another device.
    settings: EncoderSettings,
    /// `None` only after moving to another device failed.
    stream: Option<Stream>,
    frames: FrameLoop,
    stats: Stats,
    _timer: FineTimer,
}

// SAFETY: the encoder is created, used and dropped on the encoder thread only;
// the COM objects never leave it.
unsafe impl Send for MfEncoder {}

impl MfEncoder {
    fn new(device: &ID3D11Device, settings: EncoderSettings) -> Result<Self> {
        let stream = Some(Stream::new(device, settings)?);
        Ok(MfEncoder { settings, stream, frames: FrameLoop::default(), stats: Stats::new(), _timer: FineTimer::start() })
    }

    fn stream(&self) -> Result<&Stream> {
        self.stream.as_ref().context("no encoder stream")
    }

    /// Starts over on `device` when capture has moved to it. The new stream
    /// begins with a keyframe.
    fn follow_device(&mut self, device: &ID3D11Device) -> Result<()> {
        if self.stream.as_ref().is_some_and(|s| s.device == *device) {
            return Ok(());
        }
        // Released first: drivers limit the number of encoders.
        self.stream = None;
        self.frames = FrameLoop::default();
        let stream = Stream::new(device, self.settings).context("move encoder to the new graphics device")?;
        tracing::info!(encoder = %stream.name, adapter = %stream.adapter, "hardware encoder moved to a new graphics device");
        self.stream = Some(stream);
        Ok(())
    }
}

impl VideoEncoder for MfEncoder {
    fn encode(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
        let picture = frame.gpu.as_ref().context("frame is not in graphics memory")?;
        self.follow_device(texture_of(picture)?.device())?;
        let stream = self.stream.as_mut().context("no encoder stream")?;
        let start = Instant::now();
        let output = self.frames.encode(stream, picture, force_keyframe)?;
        self.stats.add(start.elapsed());
        Ok(output.map(|Output { data, keyframe, .. }| EncodedFrame { data, keyframe }))
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        self.settings.bitrate = bps;
        self.stream.as_mut().map_or(Ok(()), |stream| stream.change_bitrate(bps))
    }

    fn paces_minor_changes(&self) -> bool {
        false
    }
}

/// Average time per frame, logged now and then.
struct Stats {
    since: Instant,
    frames: u32,
    total: Duration,
}

impl Stats {
    fn new() -> Self {
        Stats { since: Instant::now(), frames: 0, total: Duration::ZERO }
    }

    fn add(&mut self, elapsed: Duration) {
        self.frames += 1;
        self.total += elapsed;
        if self.since.elapsed() >= STATS_INTERVAL {
            let average_ms = self.total.as_secs_f64() * 1000.0 / f64::from(self.frames);
            tracing::debug!(frames = self.frames, average_ms = format!("{average_ms:.1}"), "hardware encoding time");
            *self = Stats::new();
        }
    }
}

/// Shuts the encoder object down when dropped, as its activation object requires.
struct Activated(IMFActivate);

impl Drop for Activated {
    fn drop(&mut self) {
        // SAFETY: valid object, no longer used.
        if let Err(e) = unsafe { self.0.ShutdownObject() } {
            tracing::debug!(error = %e, "encoder shutdown failed");
        }
    }
}

/// One running encoder on one device. Fields drop in order: the encoder is
/// shut down first and Media Foundation last.
struct Stream {
    _activated: Activated,
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    _manager: IMFDXGIDeviceManager,
    device: ID3D11Device,
    name: String,
    adapter: String,
    fps: u32,
    /// The encoder's default buffer is kept until the bitrate falls below this.
    max_bitrate: u32,
    /// Bitrate in effect.
    bitrate: u32,
    /// Whether the rate control also takes a peak bitrate.
    variable_bitrate: bool,
    /// Size of the rate control buffer on slow links.
    buffer_bytes: u32,
    /// The buffer has that size instead of the encoder's default.
    buffer_limited: bool,
    input_id: u32,
    output_id: u32,
    streaming: bool,
    parameter_sets: ParameterSets,
    profile_checked: bool,
    mf: MediaFoundation,
}

impl Stream {
    fn new(device: &ID3D11Device, settings: EncoderSettings) -> Result<Self> {
        let mf = MediaFoundation::start()?;
        let (luid, adapter) = adapter_of(device)?;
        let activate = find_encoder(&mf, luid)?.with_context(|| format!("no hardware H.264 encoder on {adapter}"))?;
        let name = friendly_name(&activate);
        let activated = Activated(activate);
        // SAFETY: valid activation object.
        let transform: IMFTransform = unsafe { activated.0.ActivateObject() }.with_context(|| format!("activate {name}"))?;
        let manager = bind_device(&mf, &transform, device).with_context(|| format!("bind {name} to {adapter}"))?;
        let (input_id, output_id) = stream_ids(&transform);
        let mut stream = Stream {
            events: transform.cast()?,
            codec: transform.cast().context("no ICodecAPI")?,
            _activated: activated,
            transform,
            _manager: manager,
            device: device.clone(),
            name,
            adapter,
            fps: settings.fps.max(1),
            max_bitrate: settings.max_bitrate,
            bitrate: settings.bitrate,
            variable_bitrate: false,
            buffer_bytes: (f64::from(settings.width) * f64::from(settings.height) * BUFFER_BYTES_PER_PIXEL) as u32,
            buffer_limited: false,
            input_id,
            output_id,
            streaming: false,
            parameter_sets: ParameterSets::default(),
            profile_checked: false,
            mf,
        };
        stream.configure(settings).with_context(|| format!("configure {}", stream.name))?;
        stream.begin()?;
        Ok(stream)
    }

    fn configure(&mut self, settings: EncoderSettings) -> Result<()> {
        let bitrate = self.allowed_bitrate(settings.bitrate);
        self.bitrate = bitrate;
        // Some encoders only take the rate control before the media types and
        // others only after them, so it is set both times and has to work the
        // second time.
        let _ = self.set_variable_bitrate(bitrate).or_else(|_| self.set_constant_bitrate(bitrate));
        if !self.try_set("longest GOP size", &CODECAPI_AVEncMPVGOPSize, &ENCODER_GOP_FRAMES.into()) {
            self.try_set("GOP size", &CODECAPI_AVEncMPVGOPSize, &(self.fps * FALLBACK_GOP_SECONDS).into());
        }
        self.try_set("low latency", &CODECAPI_AVLowLatencyMode, &true.into());
        self.try_set("B frames", &CODECAPI_AVEncMPVDefaultBPictureCount, &0u32.into());
        self.try_set("reference frames", &CODECAPI_AVEncVideoMaxNumRefFrame, &1u32.into());
        self.set_output_type(settings)?;
        self.set_input_type(settings)?;
        // These only take effect once the media types are set.
        self.try_set("temporal layers", &CODECAPI_AVEncVideoTemporalLayerCount, &1u32.into());
        self.limit_quality();
        match self.set_variable_bitrate(bitrate) {
            Ok(()) => {
                self.variable_bitrate = true;
                tracing::info!(encoder = %self.name, bitrate, "variable bitrate set");
            }
            Err(e) => {
                self.set_constant_bitrate(bitrate)?;
                tracing::warn!(encoder = %self.name, bitrate, error = format!("{e:#}"), "no variable bitrate, using constant bitrate");
            }
        }
        self.limit_buffer();
        Ok(())
    }

    /// At most `bitrate`, and less when little changes.
    fn set_variable_bitrate(&self, bitrate: u32) -> Result<()> {
        let mode = eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32;
        self.set(&CODECAPI_AVEncCommonRateControlMode, &mode.into()).context("set variable bitrate")?;
        self.set(&CODECAPI_AVEncCommonMeanBitRate, &bitrate.into()).context("set mean bitrate")?;
        self.set(&CODECAPI_AVEncCommonMaxBitRate, &bitrate.into()).context("set peak bitrate")
    }

    /// Has to happen before streaming starts; later changes are ignored. Not
    /// checked with `IsSupported`, which denies it on drivers that do apply it.
    fn limit_quality(&self) {
        match self.set(&CODECAPI_AVEncVideoMinQP, &MIN_QP.into()) {
            Ok(()) => tracing::debug!(encoder = %self.name, min_qp = MIN_QP, "quality limit set"),
            Err(e) => {
                tracing::warn!(encoder = %self.name, error = format!("{e:#}"), "no quality limit, small changes may use much bandwidth")
            }
        }
    }

    /// For encoders that cannot limit the peak of a variable bitrate.
    fn set_constant_bitrate(&self, bitrate: u32) -> Result<()> {
        let mode = eAVEncCommonRateControlMode_CBR.0 as u32;
        self.set(&CODECAPI_AVEncCommonRateControlMode, &mode.into()).context("set constant bitrate")?;
        self.set(&CODECAPI_AVEncCommonMeanBitRate, &bitrate.into()).context("set bitrate")
    }

    /// Changes the bitrate of the running stream.
    fn change_bitrate(&mut self, bps: u32) -> Result<()> {
        ensure!(bps > 0, "bitrate is zero");
        let bps = self.allowed_bitrate(bps);
        let mean = (&CODECAPI_AVEncCommonMeanBitRate, "change mean bitrate");
        let peak = (&CODECAPI_AVEncCommonMaxBitRate, "change peak bitrate");
        // The peak never falls below the mean on the way.
        let order = if bps < self.bitrate { [mean, peak] } else { [peak, mean] };
        for (key, what) in order {
            if self.variable_bitrate || *key == CODECAPI_AVEncCommonMeanBitRate {
                self.set(key, &bps.into()).context(what)?;
            }
        }
        self.bitrate = bps;
        self.limit_buffer();
        Ok(())
    }

    /// `bps`, or less if the limited buffer is too small for it. That happens to
    /// scaled pictures only, whose preset is that of the full size, and they
    /// are replaced by larger ones at such a bitrate anyway.
    fn allowed_bitrate(&self, bps: u32) -> u32 {
        if !self.buffer_limited && bps >= self.max_bitrate {
            return bps;
        }
        bps.min((f64::from(self.buffer_bytes) * 8.0 * f64::from(self.fps) / BUFFER_FRAMES) as u32)
    }

    /// Limits the rate control buffer once the bitrate is below the preset's.
    /// It then stays the same whatever the bitrate: each change of its size
    /// costs a keyframe, and a frame that no longer fits stops the encoder.
    fn limit_buffer(&mut self) {
        if self.buffer_limited || self.bitrate >= self.max_bitrate {
            return;
        }
        let bytes = self.buffer_bytes;
        // In bytes for H.264.
        match self.set(&CODECAPI_AVEncCommonBufferSize, &bytes.into()) {
            Ok(()) => {
                self.buffer_limited = true;
                tracing::debug!(encoder = %self.name, bytes, max_bitrate = self.allowed_bitrate(u32::MAX), "rate control buffer limited");
            }
            Err(e) => tracing::debug!(encoder = %self.name, bytes, error = format!("{e:#}"), "rate control buffer not limited"),
        }
    }

    fn set(&self, key: &GUID, value: &VARIANT) -> Result<()> {
        // SAFETY: valid object, key and value.
        Ok(unsafe { self.codec.SetValue(key, value) }?)
    }

    /// Sets a property the stream also works without. False if that failed.
    fn try_set(&self, what: &str, key: &GUID, value: &VARIANT) -> bool {
        // SAFETY: valid object and key.
        let result = unsafe { self.codec.IsSupported(key) }.map_err(Into::into).and_then(|()| self.set(key, value));
        if let Err(e) = result {
            tracing::debug!(encoder = %self.name, error = %e, "{what} not set");
            return false;
        }
        true
    }

    /// An H.264 or NV12 type with the attributes both share.
    fn video_type(&self, subtype: &GUID, settings: EncoderSettings) -> Result<IMFMediaType> {
        let media_type = self.mf.media_type()?;
        let pair = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
        // SAFETY: valid object; keys and values have the documented types.
        unsafe {
            media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            media_type.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            media_type.SetUINT64(&MF_MT_FRAME_SIZE, pair(settings.width, settings.height))?;
            media_type.SetUINT64(&MF_MT_FRAME_RATE, pair(self.fps, 1))?;
            media_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        }
        Ok(media_type)
    }

    /// The first profile the encoder accepts.
    fn set_output_type(&self, settings: EncoderSettings) -> Result<()> {
        let media_type = self.video_type(&MFVideoFormat_H264, settings)?;
        // SAFETY: valid object; the value has the documented type.
        unsafe { media_type.SetUINT32(&MF_MT_AVG_BITRATE, self.bitrate) }?;
        let mut last = None;
        for profile in PROFILES {
            // SAFETY: valid objects.
            let result = unsafe {
                media_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32)?;
                self.transform.SetOutputType(self.output_id, &media_type, 0)
            };
            match result {
                Ok(()) => {
                    tracing::debug!(encoder = %self.name, profile = profile.0, "output type accepted");
                    return Ok(());
                }
                Err(e) => last = Some(e),
            }
        }
        let error = last.map(|e| e.to_string()).unwrap_or_default();
        bail!("no output type accepted for {}x{}: {error}", settings.width, settings.height)
    }

    fn set_input_type(&self, settings: EncoderSettings) -> Result<()> {
        let media_type = self.video_type(&MFVideoFormat_NV12, settings)?;
        // SAFETY: valid objects.
        unsafe { self.transform.SetInputType(self.input_id, &media_type, 0) }.context("set input type")
    }

    fn begin(&mut self) -> Result<()> {
        self.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING)?;
        self.streaming = true;
        self.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM)
    }

    fn message(&self, message: MFT_MESSAGE_TYPE) -> Result<()> {
        // SAFETY: valid object; these messages take no parameter.
        unsafe { self.transform.ProcessMessage(message, 0) }.with_context(|| format!("encoder message {:#x}", message.0))
    }

    /// Fetches one output; `None` on a format change.
    fn process_output(&self) -> Result<Option<IMFSample>> {
        // SAFETY: valid object.
        let info = unsafe { self.transform.GetOutputStreamInfo(self.output_id) }.context("get output stream info")?;
        let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let sample = if provides { None } else { Some(self.mf.memory_sample(info.cbSize)?) };
        let mut buffers =
            [MFT_OUTPUT_DATA_BUFFER { dwStreamID: self.output_id, pSample: ManuallyDrop::new(sample), ..Default::default() }];
        let mut status = 0;
        // SAFETY: one initialized buffer and a valid out-pointer.
        let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
        let [buffer] = buffers;
        let sample = ManuallyDrop::into_inner(buffer.pSample);
        drop(ManuallyDrop::into_inner(buffer.pEvents));
        match result {
            Ok(()) => Ok(Some(sample.context("output without a sample")?)),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                self.accept_new_output_type()?;
                Ok(None)
            }
            Err(e) => Err(e).context("ProcessOutput"),
        }
    }

    fn accept_new_output_type(&self) -> Result<()> {
        // SAFETY: valid objects.
        unsafe {
            let media_type = self.transform.GetOutputAvailableType(self.output_id, 0).context("get new output type")?;
            self.transform.SetOutputType(self.output_id, &media_type, 0).context("set new output type")
        }
    }

    /// A keyframe the client can start decoding from.
    fn complete_keyframe(&mut self, data: Vec<u8>) -> Result<Vec<u8>> {
        if !self.parameter_sets.is_complete() {
            if let Some(header) = self.sequence_header() {
                self.parameter_sets.remember(&header);
            }
        }
        let data = self.parameter_sets.complete(data)?;
        if !std::mem::replace(&mut self.profile_checked, true) {
            let (profile, level) = profile_and_level(&data).context("unreadable SPS")?;
            tracing::info!(encoder = %self.name, profile, level, "hardware stream started");
            ensure!(DECODABLE_PROFILES.contains(&profile), "the client cannot decode H.264 profile {profile}");
        }
        Ok(data)
    }

    /// The parameter sets stored with the output type, if any.
    fn sequence_header(&self) -> Option<Vec<u8>> {
        // SAFETY: valid objects; the buffer has the size asked for.
        unsafe {
            let media_type = self.transform.GetOutputCurrentType(self.output_id).ok()?;
            let mut header = vec![0; media_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()? as usize];
            media_type.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None).ok()?;
            Some(header)
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.streaming {
            return;
        }
        for message in [MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING] {
            if let Err(e) = self.message(message) {
                tracing::debug!(error = %e, "stopping the encoder");
            }
        }
    }
}

impl AsyncEncoder for Stream {
    type Frame = Arc<dyn GpuPicture>;

    fn poll_event(&mut self) -> Result<Option<Event>> {
        // SAFETY: valid object.
        let event = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(None),
            event => event.context("get encoder event")?,
        };
        // SAFETY: valid object.
        let (kind, status) = unsafe { (event.GetType()?, event.GetStatus()?) };
        status.ok().context("encoder reported an error")?;
        let kind = MF_EVENT_TYPE(kind as i32);
        ensure!(kind != MEError, "encoder reported an error");
        Ok(Some(if kind == METransformNeedInput {
            Event::NeedInput
        } else if kind == METransformHaveOutput {
            Event::HaveOutput
        } else {
            Event::Other
        }))
    }

    fn idle(&mut self) {
        std::thread::sleep(Duration::from_millis(1));
    }

    fn submit(&mut self, index: i64, picture: &Self::Frame, force_keyframe: bool) -> Result<()> {
        if force_keyframe {
            self.set(&CODECAPI_AVEncVideoForceKeyFrame, &1u32.into()).context("request keyframe")?;
        }
        let fps = i64::from(self.fps);
        let sample = input_sample(&self.mf, picture, index * TICKS / fps, TICKS / fps)?;
        // SAFETY: valid objects.
        unsafe { self.transform.ProcessInput(self.input_id, &sample, 0) }.context("ProcessInput")
    }

    fn take_output(&mut self) -> Result<Option<Output>> {
        let Some(sample) = self.process_output()? else { return Ok(None) };
        // SAFETY: valid object.
        let time = unsafe { sample.GetSampleTime() }.context("output without a time")?;
        // Nearest frame, since the time was rounded down.
        let index = (time * i64::from(self.fps) + TICKS / 2) / TICKS;
        let data = sample_bytes(&sample)?;
        self.parameter_sets.remember(&data);
        let keyframe = has_idr(&data);
        let data = if keyframe { self.complete_keyframe(data)? } else { data };
        Ok(Some(Output { index, data, keyframe }))
    }
}

fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    let (mut data, mut len) = (std::ptr::null_mut(), 0);
    // SAFETY: valid objects and out-pointers; the bytes are copied before Unlock.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().context("get output buffer")?;
        buffer.Lock(&mut data, None, Some(&mut len)).context("lock output buffer")?;
        let bytes = if data.is_null() { Vec::new() } else { std::slice::from_raw_parts(data, len as usize).to_vec() };
        buffer.Unlock()?;
        Ok(bytes)
    }
}

/// The adapter `device` runs on: its LUID and name.
fn adapter_of(device: &ID3D11Device) -> Result<(LUID, String)> {
    let dxgi: IDXGIDevice = device.cast()?;
    // SAFETY: valid objects.
    let desc = unsafe { dxgi.GetAdapter()?.GetDesc() }?;
    Ok((desc.AdapterLuid, from_wide(&desc.Description)))
}

/// The best hardware encoder NV12 -> H.264 on the adapter `luid`.
fn find_encoder(mf: &MediaFoundation, luid: LUID) -> Result<Option<IMFActivate>> {
    let attributes = mf.attributes(1)?;
    let mut blob = [0; 8];
    blob[..4].copy_from_slice(&luid.LowPart.to_ne_bytes());
    blob[4..].copy_from_slice(&luid.HighPart.to_ne_bytes());
    // SAFETY: valid object; the value is a LUID as documented.
    unsafe { attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &blob) }?;
    let info = |subtype| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    let found = mf.video_encoders(flags, &info(MFVideoFormat_NV12), &info(MFVideoFormat_H264), &attributes)?;
    Ok(found.into_iter().next())
}

fn friendly_name(activate: &IMFActivate) -> String {
    let mut name = [0u16; 128];
    // SAFETY: valid object and buffer.
    match unsafe { activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut name, None) } {
        Ok(()) => from_wide(&name),
        Err(_) => "unnamed encoder".into(),
    }
}

/// Unlocks the asynchronous encoder and gives it the device its input is on.
fn bind_device(mf: &MediaFoundation, transform: &IMFTransform, device: &ID3D11Device) -> Result<IMFDXGIDeviceManager> {
    // SAFETY: valid objects; the encoder takes its own reference to the manager.
    unsafe {
        let attributes = transform.GetAttributes()?;
        attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        ensure!(attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0, "encoder does not take D3D11 textures");
        let (manager, token) = mf.device_manager()?;
        manager.ResetDevice(device, token).context("ResetDevice")?;
        transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize).context("set device manager")?;
        Ok(manager)
    }
}

/// Input and output stream identifiers; both 0 when the encoder has fixed ones.
fn stream_ids(transform: &IMFTransform) -> (u32, u32) {
    let (mut input, mut output) = ([0], [0]);
    // SAFETY: valid object; hardware encoders have one stream each way.
    match unsafe { transform.GetStreamIDs(&mut input, &mut output) } {
        Ok(()) => (input[0], output[0]),
        Err(_) => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use openh264::decoder::{DecodedYUV, Decoder};
    use openh264::formats::YUVSource;
    use windows::Win32::Graphics::Direct3D11::D3D11_BIND_RENDER_TARGET;

    use super::*;
    use crate::video::scale::Blur;
    use crate::video::test_support::{
        luma_psnr, noise_luma, scroll_with_bitrate_changes, sharpen_still_picture, text_page, text_page_luma, BitratePhase,
    };
    use crate::video::{bitrate_for_frame_bytes, has_b_slice, prefer_hardware_factory, target_bitrate, HardwareFactory, HardwareGate};
    use crate::windows::convert::Rotation;
    use crate::windows::gpu::test_support::{bgra_texture, device_or_skip};
    use crate::windows::gpu::Converter;

    /// Makes numbered test pictures on one device.
    struct Pictures {
        device: ID3D11Device,
        converter: Converter,
        size: (u32, u32),
    }

    /// Blocks across the top that show the frame number in binary.
    const MARK_BITS: usize = 10;

    impl Pictures {
        fn new(device: &ID3D11Device, size: (u32, u32)) -> Self {
            Pictures { device: device.clone(), converter: Converter::new(device, size, Rotation::Identity, size).unwrap(), size }
        }

        /// A moving gradient under the frame number.
        fn frame(&mut self, number: usize) -> RawFrame {
            let (w, h) = (self.size.0 as usize, self.size.1 as usize);
            let mut bgra = vec![255; w * h * 4];
            for (i, px) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                let value = if y < h / 8 {
                    if number >> (x * MARK_BITS / w) & 1 == 1 { 255 } else { 0 }
                } else {
                    // A triangle wave: no hard edges for the encoder to blur.
                    let phase = (x + y + number * 4) % 510;
                    phase.min(510 - phase) as u8
                };
                px[..3].fill(value);
            }
            self.convert(&bgra)
        }

        /// A page of glyph-like strokes where only a small square changes with
        /// `number`, like a spinner beside text.
        fn page(&mut self, number: usize) -> RawFrame {
            let w = self.size.0 as usize;
            let mut bgra = vec![255; w * self.size.1 as usize * 4];
            for (i, px) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                if (100..300).contains(&x) && (100..300).contains(&y) {
                    px[..3].copy_from_slice(&[(number * 37) as u8, (number * 71) as u8, (number * 113) as u8]);
                } else if glyph_stroke(x, y) {
                    // Uneven like antialiased text, which is costly to code finely.
                    px[..3].fill(((x * 31) ^ (y * 17)).wrapping_mul(2_654_435_761) as u8 % 200);
                }
            }
            self.convert(&bgra)
        }

        /// A page of text scrolled down by `scroll` rows.
        fn text(&mut self, scroll: usize) -> RawFrame {
            self.gray(&text_page_luma(self.size.0, self.size.1, scroll))
        }

        fn gray(&mut self, levels: &[u8]) -> RawFrame {
            let bgra: Vec<u8> = levels.iter().flat_map(|&level| [level, level, level, 255]).collect();
            self.convert(&bgra)
        }

        fn convert(&mut self, bgra: &[u8]) -> RawFrame {
            let image = bgra_texture(&self.device, self.size, D3D11_BIND_RENDER_TARGET.0 as u32, bgra);
            RawFrame::on_gpu(self.size.0, self.size.1, self.converter.convert(&image).unwrap(), 0).unwrap()
        }
    }

    /// Two-pixel strokes in 16x32 cells, a different mix in each cell.
    fn glyph_stroke(x: usize, y: usize) -> bool {
        let (cell, cx, cy) = ((x / 16).wrapping_mul(7919) ^ (y / 32).wrapping_mul(104_729), x % 16, y % 32);
        if cell % 6 == 0 || !(6..26).contains(&cy) || !(2..14).contains(&cx) {
            return false;
        }
        (cell & 1 != 0 && cx < 4) || (cell & 2 != 0 && cx >= 12) || (cell & 4 != 0 && cy < 8) || (cell & 8 != 0 && (15..17).contains(&cy)) || cy >= 24
    }

    fn number_shown(decoded: &DecodedYUV<'_>) -> usize {
        let ((w, h), stride) = (decoded.dimensions(), decoded.strides().0);
        let y = h / 16;
        (0..MARK_BITS).filter(|bit| decoded.y()[y * stride + (2 * bit + 1) * w / (2 * MARK_BITS)] > 126).map(|bit| 1 << bit).sum()
    }

    /// `None`, printed as `skipping`, on graphics cards without an encoder.
    fn encoder_or_skip(device: &ID3D11Device, settings: EncoderSettings) -> Option<MfEncoder> {
        let mf = MediaFoundation::start().unwrap();
        let (luid, adapter) = adapter_of(device).unwrap();
        if find_encoder(&mf, luid).unwrap().is_none() {
            eprintln!("skipping: no hardware encoder on {adapter}");
            return None;
        }
        Some(MfEncoder::new(device, settings).unwrap())
    }

    fn settings((width, height): (u32, u32), fps: u32) -> EncoderSettings {
        let bitrate = target_bitrate(width, height, fps, 0.15);
        EncoderSettings { width, height, fps, bitrate, max_bitrate: bitrate }
    }

    /// Encodes `count` frames with a keyframe forced halfway and checks each
    /// one as the client's decoder sees it.
    fn round_trip(size: (u32, u32), count: usize) {
        let Some(device) = device_or_skip() else { return };
        let mut pictures = Pictures::new(&device, size);
        let Some(mut encoder) = encoder_or_skip(&device, settings(size, 30)) else { return };
        println!("{} on {}", encoder.stream().unwrap().name, encoder.stream().unwrap().adapter);
        let mut decoder = Decoder::new().unwrap();
        let (mut spent, mut worst) = (Duration::ZERO, f64::MAX);
        for i in 0..count {
            let frame = pictures.frame(i);
            let force = i == count / 2;
            let start = Instant::now();
            let encoded = encoder.encode(&frame, force).unwrap().unwrap_or_else(|| panic!("frame {i}: no output"));
            spent += start.elapsed();
            assert_eq!(encoded.keyframe, has_idr(&encoded.data));
            if i == 0 || force {
                assert!(encoded.keyframe, "frame {i}");
                assert!(profile_and_level(&encoded.data).is_some(), "keyframe {i} without SPS");
            }
            assert!(!has_b_slice(&encoded.data), "frame {i} has B slices");
            let decoded = decoder.decode(&encoded.data).unwrap().unwrap_or_else(|| panic!("frame {i}: no picture"));
            assert_eq!(decoded.dimensions(), (size.0 as usize, size.1 as usize));
            assert_eq!(number_shown(&decoded), i, "wrong picture");
            let psnr = luma_psnr(&decoded, &frame);
            worst = worst.min(psnr);
            assert!(psnr > 28.0, "frame {i}: luma PSNR {psnr:.1} dB");
        }
        println!("{size:?}: {:.1} ms per frame, worst PSNR {worst:.1} dB", spent.as_secs_f64() * 1000.0 / count as f64);
    }

    #[test]
    fn frames_decode_with_the_client_decoder() {
        round_trip((2560, 1440), 300);
    }

    #[test]
    fn other_sizes_decode_too() {
        for size in [(1366, 768), (1920, 1080), (3840, 2160), crate::video::output_size(2560, 1600, 2.0, 4096)] {
            round_trip(size, 6);
        }
    }

    /// A static screen sends one frame only.
    #[test]
    fn a_single_frame_gets_its_output() {
        let Some(device) = device_or_skip() else { return };
        let Some(mut encoder) = encoder_or_skip(&device, settings((1920, 1080), 60)) else { return };
        let encoded = encoder.encode(&Pictures::new(&device, (1920, 1080)).frame(1), true).unwrap().unwrap();
        assert!(encoded.keyframe);
        assert!(!encoder.paces_minor_changes());
    }

    /// A client that asks for a keyframe while nothing changes gets the current
    /// picture again, with everything needed to start decoding there.
    #[test]
    fn a_static_picture_can_be_sent_again_as_a_keyframe() {
        let Some(device) = device_or_skip() else { return };
        let size = (2560, 1440);
        let Some(mut encoder) = encoder_or_skip(&device, settings(size, 30)) else { return };
        let mut pictures = Pictures::new(&device, size);
        encoder.encode(&pictures.frame(1), true).unwrap().unwrap();
        let last = pictures.frame(2);
        assert!(!encoder.encode(&last, false).unwrap().unwrap().keyframe);
        std::thread::sleep(Duration::from_millis(500));

        let encoded = encoder.encode(&last, true).unwrap().unwrap();
        assert!(encoded.keyframe);
        let mut sets = ParameterSets::default();
        sets.remember(&encoded.data);
        assert!(sets.is_complete(), "keyframe without SPS and PPS");
        let mut decoder = Decoder::new().unwrap();
        let decoded = decoder.decode(&encoded.data).unwrap().unwrap();
        assert_eq!(number_shown(&decoded), 2);
        let psnr = luma_psnr(&decoded, &last);
        assert!(psnr > 30.0, "luma PSNR {psnr:.1} dB");
    }

    #[test]
    fn a_new_device_starts_with_a_keyframe() {
        let (Some(old), Some(new)) = (device_or_skip(), device_or_skip()) else { return };
        let size = (1280, 720);
        let Some(mut encoder) = encoder_or_skip(&old, settings(size, 30)) else { return };
        let mut decoder = Decoder::new().unwrap();
        for device in [&old, &new] {
            let mut pictures = Pictures::new(device, size);
            for i in 0..5 {
                let encoded = encoder.encode(&pictures.frame(i), false).unwrap().unwrap();
                assert_eq!(encoded.keyframe, i == 0, "frame {i}");
                assert_eq!(number_shown(&decoder.decode(&encoded.data).unwrap().unwrap()), i);
            }
        }
    }

    /// The bitrate follows the size of the change instead of filling the target,
    /// also once the encoder has had time to save up unused bits, and the text
    /// around the change stays sharp.
    #[test]
    fn small_changes_need_little_bandwidth() {
        const SECONDS: usize = 20;
        let Some(device) = device_or_skip() else { return };
        let (size, fps) = ((2560, 1440), 30);
        let Some(mut encoder) = encoder_or_skip(&device, settings(size, fps)) else { return };
        let mut pictures = Pictures::new(&device, size);
        let mut decoder = Decoder::new().unwrap();
        let (mut per_second, mut lowest_psnr) = (Vec::new(), f64::MAX);
        for second in 0..SECONDS {
            let (mut bits, mut has_keyframe) = (0, false);
            for i in 0..fps as usize {
                let frame = pictures.page(second * fps as usize + i);
                let encoded = encoder.encode(&frame, false).unwrap().unwrap();
                let decoded = decoder.decode(&encoded.data).unwrap().unwrap();
                bits += encoded.data.len() * 8;
                has_keyframe |= encoded.keyframe;
                if i + 1 == fps as usize {
                    lowest_psnr = lowest_psnr.min(luma_psnr(&decoded, &frame));
                }
            }
            per_second.push((bits, has_keyframe));
        }
        let limit = target_bitrate(size.0, size.1, fps, 0.15) as usize / 4;
        let kbits: Vec<_> = per_second.iter().map(|(bits, _)| bits / 1000).collect();
        println!("small changes: {kbits:?} kbit in each second, limit {}, lowest PSNR {lowest_psnr:.1} dB", limit / 1000);
        let settled = &per_second[SECONDS / 2..];
        let average = settled.iter().map(|(bits, _)| bits).sum::<usize>() / settled.len();
        assert!(average < limit, "{average} bit/s for a small change");
        // A keyframe costs as much as the whole page; the first one takes a
        // second to settle.
        for (second, (bits, _)) in per_second.iter().enumerate().skip(2).filter(|(_, (_, has_keyframe))| !has_keyframe) {
            assert!(*bits < limit, "{bits} bits in second {second} for a small change");
        }
        assert!(lowest_psnr > 42.0, "text PSNR {lowest_psnr:.1} dB");
    }

    /// Input textures go back to the pool once the encoder is done with them.
    #[test]
    fn textures_return_to_the_pool() {
        let Some(device) = device_or_skip() else { return };
        let mut pictures = Pictures::new(&device, (640, 480));
        let Some(mut encoder) = encoder_or_skip(&device, settings((640, 480), 60)) else { return };
        for i in 0..100 {
            encoder.encode(&pictures.frame(i), false).unwrap().unwrap();
        }
    }

    const PAGE: (u32, u32) = (2560, 1440);

    /// The output follows a bitrate that drops to an eighth and returns; every
    /// frame has to decode.
    #[test]
    fn bitrate_can_drop_to_an_eighth_and_return() {
        let Some(device) = device_or_skip() else { return };
        let settings = settings(PAGE, 30);
        let Some(mut encoder) = encoder_or_skip(&device, settings) else { return };
        let mut pictures = Pictures::new(&device, PAGE);
        let phases = scroll_with_bitrate_changes(&mut encoder, settings, |scroll| pictures.text(scroll));
        let stream = encoder.stream().unwrap();
        println!("{}: variable bitrate {}, buffer limited {}", stream.name, stream.variable_bitrate, stream.buffer_limited);
        let [low, high] = phases.each_ref().map(|phase: &BitratePhase| phase.average_frame_bytes as f64);
        for (name, phase) in ["an eighth", "back to full"].iter().zip(&phases) {
            println!("{name}: {phase}");
        }
        println!("frames after the return are {:.2} times as large as at an eighth", high / low);
        assert!(phases[0].ratio_to_target() <= 1.3, "bitrate did not drop");
        assert!(high >= 2.0 * low, "bitrate did not return");
    }

    /// Pictures of every cost that fit in the pool: a few scrolled pages, the
    /// same number of other pages, and noise.
    fn varied_pictures(pictures: &mut Pictures) -> [Vec<RawFrame>; 3] {
        let scrolled = (0..3).map(|i| pictures.text(i * 80)).collect();
        let others = (0..3).map(|i| pictures.text(50_000 + i * 80)).collect();
        let noise = pictures.gray(&noise_luma(pictures.size.0, pictures.size.1, 1));
        [scrolled, others, vec![noise]]
    }

    /// Changes the bitrate between `full` and a `divisor`th of it while the
    /// picture changes too. Only the first drop may cost a keyframe nobody
    /// asked for.
    fn change_bitrates(encoder: &mut MfEncoder, full: u32, divisor: u32, [scrolled, others, noise]: &[Vec<RawFrame>; 3]) {
        let low = full / divisor;
        let buffer = encoder.stream().unwrap().buffer_bytes as usize;
        let mut encode = |what: &str, bitrate: u32, pages: &[RawFrame], force: bool| {
            encoder.set_bitrate(bitrate).unwrap();
            let (mut largest, mut keyframes) = (0, 0);
            for i in 0..12 {
                let encoded = encoder.encode(&pages[i % pages.len()], force && i == 0);
                let encoded = encoded.unwrap_or_else(|e| panic!("{what} at 1/{divisor}, frame {i}: {e:#}"));
                let encoded = encoded.unwrap_or_else(|| panic!("{what} at 1/{divisor}, frame {i}: no output"));
                largest = largest.max(encoded.data.len());
                keyframes += u32::from(encoded.keyframe);
            }
            println!("1/{divisor} {what}: {keyframes} keyframes, largest frame {largest} bytes, buffer {buffer}");
            assert!(what == "start" || largest <= buffer, "{what} at 1/{divisor}: frame exceeds the buffer");
            keyframes
        };
        encode("start", full, scrolled, false);
        encode("first drop", low, scrolled, false);
        for round in 0..2 {
            let unasked = encode("new page", low, others, false)
                + encode("small raise", low / 4 * 5, scrolled, false)
                + encode("raise", full, scrolled, false)
                + encode("new page after the raise", full, others, false)
                + encode("drop", low, scrolled, false);
            assert_eq!(unasked, 0, "1/{divisor}, round {round}: keyframes nobody asked for");
            encode("noise", low, noise, true);
            encode("raised noise", full, noise, true);
            encode("keyframe", low, scrolled, true);
        }
    }

    /// The encoder keeps going whatever the bitrate and the picture change to,
    /// at every size a slow link leads to.
    #[test]
    fn bitrate_changes_do_not_stop_the_encoder() {
        let Some(device) = device_or_skip() else { return };
        for (size, fps, bits_per_pixel) in
            [(PAGE, 30, 0.15), ((1920, 1080), 30, 0.15), ((1280, 720), 30, 0.15), ((1280, 720), 30, 0.1), (PAGE, 60, 0.2)]
        {
            let pictures = varied_pictures(&mut Pictures::new(&device, size));
            let bitrate = target_bitrate(size.0, size.1, fps, bits_per_pixel);
            let settings = EncoderSettings { bitrate, max_bitrate: bitrate, ..settings(size, fps) };
            for divisor in [2, 8, 32] {
                let Some(mut encoder) = encoder_or_skip(&device, settings) else { return };
                println!("{size:?} at {fps} fps, {bits_per_pixel} bits per pixel");
                change_bitrates(&mut encoder, bitrate, divisor, &pictures);
            }
        }
    }

    /// Scaled pictures keep the preset of the full size, which is far above
    /// what their own buffer is made for.
    #[test]
    fn scaled_pictures_survive_a_bitrate_raised_to_the_preset() {
        let Some(device) = device_or_skip() else { return };
        for bits_per_pixel in [0.15, 0.2] {
            let preset = target_bitrate(PAGE.0, PAGE.1, 30, bits_per_pixel);
            for (size, start) in [((1280, 720), 20_000), ((1280, 720), 60_000), ((1280, 720), usize::MAX), ((1920, 1080), 30_000)] {
                let settings = EncoderSettings {
                    bitrate: bitrate_for_frame_bytes(start, 30).min(preset),
                    max_bitrate: preset,
                    ..settings(size, 30)
                };
                let Some(mut encoder) = encoder_or_skip(&device, settings) else { return };
                let mut pictures = Pictures::new(&device, size);
                let mut row = 0;
                for frame_bytes in [start, 30_000, 33_000, 37_000, 45_000, 55_000, usize::MAX, 10_000, 40_000] {
                    encoder.set_bitrate(bitrate_for_frame_bytes(frame_bytes, 30).min(preset)).unwrap();
                    let mut largest = 0;
                    for i in 0..8 {
                        row += 80;
                        let encoded = encoder.encode(&pictures.text(row), false);
                        let encoded = encoded.unwrap_or_else(|e| panic!("{size:?} from {start} to {frame_bytes} bytes, frame {i}: {e:#}"));
                        largest = largest.max(encoded.unwrap().data.len());
                    }
                    println!("{size:?} from {start} to {frame_bytes}: largest frame {largest} bytes");
                }
            }
        }
    }

    /// An encoder that stops because its third frame does not fit in the buffer.
    struct Starved(MfEncoder, u32);

    impl VideoEncoder for Starved {
        fn encode(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
            self.1 += 1;
            if self.1 == 3 {
                let stream = self.0.stream.as_mut().context("no stream")?;
                stream.buffer_bytes = 16_000;
                stream.change_bitrate(500_000)?;
            }
            self.0.encode(frame, force_keyframe)
        }

        fn set_bitrate(&mut self, bps: u32) -> Result<()> {
            self.0.set_bitrate(bps)
        }

        fn paces_minor_changes(&self) -> bool {
            self.0.paces_minor_changes()
        }
    }

    /// An encoder that stopped is released, and a new one on the same device
    /// continues the stream with the frame the old one failed on.
    #[test]
    fn a_stopped_encoder_is_replaced() {
        let Some(device) = device_or_skip() else { return };
        let settings = settings(PAGE, 30);
        if encoder_or_skip(&device, settings).is_none() {
            return;
        }
        let created = Arc::new(AtomicU32::new(0));
        let count = created.clone();
        let create: HardwareFactory = Arc::new(move |frame, settings| {
            let encoder = MfEncoder::new(texture_of(frame.gpu.as_ref().unwrap())?.device(), settings)?;
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            let encoder: Box<dyn VideoEncoder> = if first { Box::new(Starved(encoder, 0)) } else { Box::new(encoder) };
            Ok(HardwareEncoder { encoder, name: "test".into(), adapter: "test".into() })
        });
        let mut encoder = prefer_hardware_factory(HardwareGate::default(), create)(settings).unwrap();
        let mut pictures = Pictures::new(&device, PAGE);
        let mut decoder = Decoder::new().unwrap();
        for i in 0..6 {
            let frame = pictures.text(i * 80);
            let encoded = encoder.encode(&frame, false).unwrap().unwrap();
            assert_eq!(encoded.keyframe, i == 0 || i == 2, "frame {i}");
            let psnr = luma_psnr(&decoder.decode(&encoded.data).unwrap().unwrap(), &frame);
            assert!(psnr > 28.0, "frame {i}: luma PSNR {psnr:.1} dB");
            assert!(!encoder.paces_minor_changes(), "frame {i}: on openh264");
        }
        assert_eq!(created.load(Ordering::SeqCst), 2, "the first one did not stop");
    }

    /// A still picture gets sharp when it is encoded again and again after the
    /// bitrate was raised.
    #[test]
    fn still_picture_after_the_bitrate_is_raised() {
        const REPETITIONS: usize = 25;
        let Some(device) = device_or_skip() else { return };
        for target in [(30_000, 69_000), (10_000, 37_000)] {
            let settings = settings(PAGE, 30);
            let Some(mut encoder) = encoder_or_skip(&device, settings) else { return };
            let mut pictures = Pictures::new(&device, PAGE);
            let still =
                sharpen_still_picture(&mut encoder, settings.fps, target, REPETITIONS, |scroll| pictures.text(scroll));
            println!("target {} then {} bytes per frame", target.0, target.1);
            println!("  new picture: {} bytes, PSNR {:.1} dB", still.first.0, still.first.1);
            let mut total = 0;
            for (i, (bytes, psnr)) in still.repeated.iter().enumerate() {
                total += bytes;
                println!("  repeat {:2}: {bytes} bytes, {total} in total, PSNR {psnr:.1} dB", i + 1);
            }
            let sharp = still.repeated.iter().position(|(_, psnr)| *psnr >= 38.0).map(|i| i + 1);
            println!("  38 dB reached after repeat {sharp:?}");
            assert!(sharp.is_some(), "still blurred");
        }
    }

    /// The first keyframe of a picture scaled down and back up is small if the
    /// encoder was created at a low bitrate.
    #[test]
    fn first_keyframe_of_blurred_pictures() {
        let Some(device) = device_or_skip() else { return };
        let full = settings(PAGE, 30);
        let low = |bytes| EncoderSettings { bitrate: bitrate_for_frame_bytes(bytes, full.fps), ..full };
        let mut pictures = Pictures::new(&device, PAGE);
        let page = text_page(PAGE.0, PAGE.1, 0);
        let cases = [(full, 1.0), (full, 0.5), (full, 0.35), (full, 0.25), (low(30_000), 0.5), (low(10_000), 0.5)];
        for (settings, factor) in cases {
            let Some(mut encoder) = encoder_or_skip(&device, settings) else { return };
            let scaled = |side: u32| (f64::from(side) * factor / 2.0).round() as u32 * 2;
            let mut blur = Blur::new(PAGE, (scaled(PAGE.0), scaled(PAGE.1)));
            let luma = &blur.apply(&page, 0).unwrap().data[..(PAGE.0 * PAGE.1) as usize];
            let frame = pictures.gray(luma);
            let encoded = encoder.encode(&frame, true).unwrap().expect("keyframe");
            assert!(encoded.keyframe);
            let mut decoder = Decoder::new().unwrap();
            let psnr = luma_psnr(&decoder.decode(&encoded.data).unwrap().expect("decoded picture"), &frame);
            let (kbps, bytes) = (settings.bitrate / 1000, encoded.data.len());
            println!("scaled to {factor}, created at {kbps} kbit/s: keyframe of {bytes} bytes, PSNR {psnr:.1} dB");
            // Larger ones would take about two seconds at 1 Mbit/s.
            assert!(settings.bitrate == full.bitrate || bytes <= 220_000, "keyframe too large for a slow link");
        }
    }
}
