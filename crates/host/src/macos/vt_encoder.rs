//! Hardware H.264 encoder on VideoToolbox, with openh264 as the fallback when
//! no hardware session can be created or the hardware encoder fails.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, ensure, Context, Result};
use block2::RcBlock;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    kCMSampleAttachmentKey_NotSync, kCMTimeInvalid, kCMVideoCodecType_H264, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
};
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelBufferWidthKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as FORMAT_420V, kCVReturnSuccess,
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool,
    CVPixelBufferUnlockBaseAddress,
};
use objc2_video_toolbox::{
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime, kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTProfileLevel_H264_High_AutoLevel,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder, VTCompressionSession, VTEncodeInfoFlags,
    VTSessionSetProperty,
};

use crate::video::{
    signed_bitrate, EncodedFrame, EncoderFactory, EncoderSettings, OpenH264Encoder, PixelFormat, RawFrame, VideoEncoder,
    ENCODER_GOP_FRAMES,
};

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Encoder factory preferring VideoToolbox. Once a hardware encoder has failed
/// to encode, encoders this factory builds afterwards are openh264.
pub fn videotoolbox_factory() -> EncoderFactory {
    let broken = Arc::new(AtomicBool::new(false));
    Box::new(move |settings| {
        if !broken.load(Ordering::Relaxed) {
            match VtEncoder::new(settings, broken.clone()) {
                Ok(enc) => return Ok(Box::new(enc) as Box<dyn VideoEncoder>),
                Err(e) => tracing::warn!(error = %e, ?settings, "hardware encoder unavailable, using openh264"),
            }
        }
        Ok(Box::new(OpenH264Encoder::new(settings)?) as Box<dyn VideoEncoder>)
    })
}

/// Encoded frames (or errors) handed back by the session's output handler.
type Outputs = Arc<Mutex<Vec<Result<EncodedFrame>>>>;

pub struct VtEncoder {
    session: CFRetained<VTCompressionSession>,
    fps: u32,
    frame_index: i64,
    outputs: Outputs,
    /// Set on an encode error so the factory stops building hardware encoders.
    broken: Arc<AtomicBool>,
}

// SAFETY: a compression session may be used from any thread as long as calls
// are not concurrent; `VtEncoder` is only driven by the one encoder thread.
unsafe impl Send for VtEncoder {}

impl VtEncoder {
    pub fn new(settings: EncoderSettings, broken: Arc<AtomicBool>) -> Result<Self> {
        let session = create_session(settings.width, settings.height)?;
        let fps = settings.fps.max(1);
        // SAFETY: valid session; every value has the type its key documents.
        unsafe {
            set_property(&session, kVTCompressionPropertyKey_RealTime, CFBoolean::new(true))?;
            set_property(&session, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel)?;
            set_property(&session, kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::new(false))?;
            set_property(&session, kVTCompressionPropertyKey_ExpectedFrameRate, &CFNumber::new_i32(fps as i32))?;
            set_property(&session, kVTCompressionPropertyKey_MaxKeyFrameInterval, &CFNumber::new_i32(ENCODER_GOP_FRAMES as i32))?;
            set_average_bitrate(&session, settings.bitrate)?;
            check(session.prepare_to_encode_frames(), "prepare encoder")?;
        }
        Ok(VtEncoder { session, fps, frame_index: 0, outputs: Arc::default(), broken })
    }

    /// A pixel buffer from the session's pool holding `frame` as NV12.
    fn pixel_buffer(&self, frame: &RawFrame) -> Result<CFRetained<CVPixelBuffer>> {
        // SAFETY: valid session; the pool matches the session's source attributes.
        let pool = unsafe { self.session.pixel_buffer_pool() }.context("encoder has no pixel buffer pool")?;
        let mut out: *mut CVPixelBuffer = ptr::null_mut();
        // SAFETY: valid pool and out pointer.
        let rc = unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out)) };
        ensure!(rc == kCVReturnSuccess && !out.is_null(), "create pixel buffer failed: {rc}");
        // SAFETY: a +1 buffer returned by a Create function.
        let buffer = unsafe { CFRetained::from_raw(NonNull::new_unchecked(out)) };
        fill_nv12(&buffer, frame)?;
        Ok(buffer)
    }

    fn encode_inner(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
        let buffer = self.pixel_buffer(frame)?;
        // SAFETY: plain value constructors.
        let (pts, duration) = unsafe { (CMTime::new(self.frame_index, self.fps as i32), CMTime::new(1, self.fps as i32)) };
        self.frame_index += 1;
        let options = force_keyframe.then(|| {
            // SAFETY: the key is a valid static CFString.
            let key = unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame };
            let value: &CFType = CFBoolean::new(true);
            CFDictionary::<CFString, CFType>::from_slices(&[key], &[value])
        });
        let outputs = self.outputs.clone();
        let handler = RcBlock::new(move |status: i32, _flags: VTEncodeInfoFlags, sample: *mut CMSampleBuffer| {
            // SAFETY: VideoToolbox passes a valid sample buffer or null.
            let result = match unsafe { sample.as_ref() } {
                _ if status != 0 => Err(anyhow!("encode failed: OSStatus {status}")),
                None => return, // dropped frame
                Some(sample) => annex_b_frame(sample),
            };
            outputs.lock().unwrap_or_else(|e| e.into_inner()).push(result);
        });
        // SAFETY: valid session, pixel buffer, options and block; the session
        // retains the block until it has been called.
        unsafe {
            let status = self.session.encode_frame_with_output_handler(
                &buffer,
                pts,
                duration,
                options.as_deref().map(|d| d.as_opaque()),
                ptr::null_mut(),
                RcBlock::as_ptr(&handler),
            );
            check(status, "encode frame")?;
            check(self.session.complete_frames(kCMTimeInvalid), "complete frames")?;
        }
        let last = self.outputs.lock().unwrap_or_else(|e| e.into_inner()).drain(..).next_back();
        last.transpose()
    }
}

impl VideoEncoder for VtEncoder {
    fn encode(&mut self, frame: &RawFrame, force_keyframe: bool) -> Result<Option<EncodedFrame>> {
        let result = self.encode_inner(frame, force_keyframe);
        if result.is_err() {
            self.broken.store(true, Ordering::Relaxed);
        }
        result
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        set_average_bitrate(&self.session, bps)
    }
}

impl Drop for VtEncoder {
    fn drop(&mut self) {
        // SAFETY: valid session; it is not used afterwards.
        unsafe { self.session.invalidate() };
    }
}

fn check(status: i32, what: &str) -> Result<()> {
    ensure!(status == 0, "{what}: OSStatus {status}");
    Ok(())
}

/// # Safety
/// `value` must have the type VideoToolbox documents for `key`.
unsafe fn set_property(session: &VTCompressionSession, key: &CFString, value: &CFType) -> Result<()> {
    // SAFETY: forwarded from the caller.
    let status = unsafe { VTSessionSetProperty(session, key, Some(value)) };
    check(status, &format!("set encoder property {key}"))
}

fn set_average_bitrate(session: &VTCompressionSession, bps: u32) -> Result<()> {
    let bitrate = CFNumber::new_i32(signed_bitrate(bps)?);
    // SAFETY: the key takes a CFNumber.
    unsafe { set_property(session, kVTCompressionPropertyKey_AverageBitRate, &bitrate) }
}

/// A hardware H.264 session taking NV12 input of `width x height`.
fn create_session(width: u32, height: u32) -> Result<CFRetained<VTCompressionSession>> {
    // SAFETY: the keys are valid static CFStrings.
    let (spec_keys, attr_keys) = unsafe {
        (
            [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder],
            [kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey],
        )
    };
    // No low-latency rate control: it makes every frame a long-term reference,
    // which the client's openh264 decoder mispredicts from.
    let yes: &CFType = CFBoolean::new(true);
    let spec = CFDictionary::<CFString, CFType>::from_slices(&spec_keys, &[yes]);
    let (format, w, h) = (CFNumber::new_i32(FORMAT_420V as i32), CFNumber::new_i32(width as i32), CFNumber::new_i32(height as i32));
    let iosurface = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    let attrs = CFDictionary::<CFString, CFType>::from_slices(&attr_keys, &[&*format, &*w, &*h, &*iosurface]);
    let mut out: *mut VTCompressionSession = ptr::null_mut();
    // SAFETY: valid dictionaries and out pointer; no callback since frames are
    // submitted with an output handler.
    let status = unsafe {
        VTCompressionSession::create(
            None,
            width as i32,
            height as i32,
            kCMVideoCodecType_H264,
            Some(spec.as_opaque()),
            Some(attrs.as_opaque()),
            None,
            None,
            ptr::null_mut::<c_void>(),
            NonNull::from(&mut out),
        )
    };
    check(status, &format!("create {width}x{height} hardware session"))?;
    let session = NonNull::new(out).context("encoder session is null")?;
    // SAFETY: a +1 session returned by a Create function.
    Ok(unsafe { CFRetained::from_raw(session) })
}

/// Copies `frame` into the NV12 planes of `buffer`, interleaving I420 chroma.
fn fill_nv12(buffer: &CVPixelBuffer, frame: &RawFrame) -> Result<()> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let luma = w * h;
    // SAFETY: valid buffer; balanced by the unlock below.
    let rc = unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::empty()) };
    ensure!(rc == kCVReturnSuccess, "lock pixel buffer failed: {rc}");
    let plane = |index: usize, rows: usize| -> Result<(&mut [u8], usize)> {
        let base = CVPixelBufferGetBaseAddressOfPlane(buffer, index);
        ensure!(!base.is_null(), "plane {index} has no base address");
        let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, index);
        ensure!(stride >= w, "plane {index} stride {stride} below width {w}");
        // SAFETY: the buffer is locked and the plane spans `stride * rows` bytes.
        Ok((unsafe { std::slice::from_raw_parts_mut(base.cast::<u8>(), stride * rows) }, stride))
    };
    let result = (|| {
        let (y, y_stride) = plane(0, h)?;
        for (dst, src) in y.chunks_mut(y_stride).zip(frame.data[..luma].chunks(w)) {
            dst[..w].copy_from_slice(src);
        }
        let (uv, uv_stride) = plane(1, h / 2)?;
        let chroma = &frame.data[luma..];
        for (row, dst) in uv.chunks_mut(uv_stride).take(h / 2).enumerate() {
            match frame.format {
                PixelFormat::Nv12 => dst[..w].copy_from_slice(&chroma[row * w..(row + 1) * w]),
                PixelFormat::I420 => {
                    let half = w / 2;
                    let (u, v) = chroma.split_at(luma / 4);
                    let (u, v) = (&u[row * half..(row + 1) * half], &v[row * half..(row + 1) * half]);
                    for (i, pair) in dst[..w].as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        pair[0] = u[i];
                        pair[1] = v[i];
                    }
                }
            }
        }
        Ok(())
    })();
    // SAFETY: paired with the successful lock above.
    unsafe { CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::empty()) };
    result
}

/// Converts one encoded sample to Annex-B, with SPS/PPS before keyframes.
fn annex_b_frame(sample: &CMSampleBuffer) -> Result<EncodedFrame> {
    let keyframe = is_keyframe(sample);
    // SAFETY: valid sample buffer for the duration of the call.
    let format = unsafe { sample.format_description() }.context("encoded sample has no format")?;
    let mut data = Vec::new();
    let mut len_size: i32 = 4;
    let mut count = 0;
    // SAFETY: valid format description and out pointers.
    let status = unsafe {
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&format, 0, ptr::null_mut(), ptr::null_mut(), &mut count, &mut len_size)
    };
    check(status, "read parameter set count")?;
    if keyframe {
        for index in 0..count {
            let (mut set, mut size) = (ptr::null::<u8>(), 0usize);
            // SAFETY: valid format description and out pointers.
            let status = unsafe {
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&format, index, &mut set, &mut size, ptr::null_mut(), ptr::null_mut())
            };
            check(status, "read parameter set")?;
            data.extend_from_slice(&START_CODE);
            // SAFETY: points into `format`, which is alive, for `size` bytes.
            data.extend_from_slice(unsafe { std::slice::from_raw_parts(set, size) });
        }
    }
    // SAFETY: valid sample buffer.
    let block = unsafe { sample.data_buffer() }.context("encoded sample has no data")?;
    // SAFETY: valid block buffer.
    let len = unsafe { block.data_length() };
    let mut avcc = vec![0u8; len];
    // SAFETY: `avcc` has room for `len` bytes.
    let status = unsafe { block.copy_data_bytes(0, len, NonNull::new_unchecked(avcc.as_mut_ptr().cast())) };
    check(status, "copy encoded data")?;
    avcc_to_annex_b(&avcc, len_size as usize, &mut data)?;
    Ok(EncodedFrame { data, keyframe })
}

/// Sync samples carry no `NotSync` attachment (or a false one).
fn is_keyframe(sample: &CMSampleBuffer) -> bool {
    // SAFETY: valid sample buffer; the array holds CFDictionary attachments.
    let Some(attachments) = (unsafe { sample.sample_attachments_array(false) }) else { return true };
    if attachments.is_empty() {
        return true;
    }
    // SAFETY: element 0 exists and is a CFDictionary.
    let dict = unsafe { &*(attachments.value_at_index(0) as *const CFDictionary) };
    // SAFETY: the key is a valid static CFString.
    let value = unsafe { dict.value((kCMSampleAttachmentKey_NotSync as *const CFString).cast()) };
    // SAFETY: when present, `NotSync` is a CFBoolean.
    value.is_null() || !unsafe { &*(value as *const CFBoolean) }.as_bool()
}

/// Rewrites length-prefixed NAL units as start-code delimited ones.
fn avcc_to_annex_b(mut avcc: &[u8], len_size: usize, out: &mut Vec<u8>) -> Result<()> {
    ensure!((1..=4).contains(&len_size), "bad NAL length size {len_size}");
    while !avcc.is_empty() {
        if avcc.len() < len_size {
            bail!("truncated NAL length");
        }
        let (prefix, rest) = avcc.split_at(len_size);
        let len = prefix.iter().fold(0usize, |acc, &b| acc << 8 | usize::from(b));
        ensure!(len <= rest.len(), "NAL unit of {len} bytes overruns sample");
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&rest[..len]);
        avcc = &rest[len..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::test_support::{check_bitrate_phases, luma_psnr, scroll_with_bitrate_changes, text_page};
    use crate::video::{target_bitrate, yuv420_len};

    #[test]
    fn converts_avcc_to_annex_b() {
        let mut out = Vec::new();
        avcc_to_annex_b(&[0, 0, 0, 2, 0x65, 1, 0, 0, 0, 1, 0x41], 4, &mut out).unwrap();
        assert_eq!(out, vec![0, 0, 0, 1, 0x65, 1, 0, 0, 0, 1, 0x41]);
        assert!(avcc_to_annex_b(&[0, 0, 0, 9, 1], 4, &mut Vec::new()).is_err());
        assert!(avcc_to_annex_b(&[0, 0], 4, &mut Vec::new()).is_err());
    }

    /// A moving gradient, so P frames carry real motion.
    fn moving_frame(w: u32, h: u32, step: usize) -> RawFrame {
        let mut data = vec![128; yuv420_len(w, h)];
        for (p, v) in data[..(w * h) as usize].iter_mut().enumerate() {
            let (x, y) = (p % w as usize, p / w as usize);
            *v = (x + y + step * 4) as u8;
        }
        RawFrame::new(w, h, PixelFormat::Nv12, data, 0).unwrap()
    }

    /// `None`, printed as `skipping`, on machines without a hardware encoder.
    fn encoder_or_skip(width: u32, height: u32, bits_per_pixel: f64) -> Option<(VtEncoder, EncoderSettings)> {
        let bitrate = target_bitrate(width, height, 30, bits_per_pixel);
        let settings = EncoderSettings { width, height, fps: 30, bitrate, max_bitrate: bitrate };
        VtEncoder::new(settings, Arc::default())
            .map(|encoder| (encoder, settings))
            .inspect_err(|e| eprintln!("skipping: no hardware encoder ({e})"))
            .ok()
    }

    #[test]
    fn minor_changes_stay_paced() {
        let Some((enc, _)) = encoder_or_skip(320, 240, 0.1) else { return };
        assert!(enc.paces_minor_changes());
    }

    /// Frames from the hardware encoder decode correctly with openh264, as
    /// the client does, across several P frames and a forced keyframe.
    #[test]
    fn hardware_frames_decode_with_openh264() {
        let (w, h) = (320, 240);
        let Some((mut enc, _)) = encoder_or_skip(w, h, 0.1) else { return };
        let mut decoder = openh264::decoder::Decoder::new().unwrap();
        for i in 0..12usize {
            let frame = moving_frame(w, h, i);
            let encoded = enc.encode(&frame, i == 6).unwrap().expect("frame output");
            assert_eq!(&encoded.data[..4], &START_CODE);
            assert_eq!(encoded.keyframe, i == 0 || i == 6, "frame {i}");
            let decoded = decoder.decode(&encoded.data).unwrap().expect("decoded picture");
            let psnr = luma_psnr(&decoded, &frame);
            assert!(psnr > 30.0, "frame {i} decodes wrong: luma PSNR {psnr:.1} dB");
        }
    }

    /// The largest size `output_size` produces still encodes and decodes.
    #[test]
    fn capped_original_size_round_trips() {
        let (w, h) = crate::video::output_size(2560, 1600, 2.0, 4096);
        let Some((mut enc, _)) = encoder_or_skip(w, h, 0.2) else { return };
        let mut decoder = openh264::decoder::Decoder::new().unwrap();
        for i in 0..3usize {
            let frame = moving_frame(w, h, i);
            let encoded = enc.encode(&frame, false).unwrap().expect("frame output");
            let decoded = decoder.decode(&encoded.data).unwrap().expect("decoded picture");
            assert!(luma_psnr(&decoded, &frame) > 30.0, "{w}x{h} frame {i}");
        }
    }

    #[test]
    fn bitrate_can_drop_to_an_eighth_and_return() {
        let (width, height) = (2560, 1440);
        let Some((mut encoder, settings)) = encoder_or_skip(width, height, 0.15) else { return };
        let phases = scroll_with_bitrate_changes(&mut encoder, settings, |scroll| text_page(width, height, scroll));
        check_bitrate_phases("VideoToolbox", &phases);
        assert!(encoder.set_bitrate(0).is_err());
    }

    /// Only the encoder thread decides when a keyframe is due.
    #[test]
    fn no_keyframes_without_a_request() {
        let Some((mut encoder, _)) = encoder_or_skip(320, 240, 0.1) else { return };
        for i in 0..400 {
            let encoded = encoder.encode(&moving_frame(320, 240, i), false).unwrap().expect("frame output");
            assert_eq!(encoded.keyframe, i == 0, "frame {i}");
        }
    }
}
