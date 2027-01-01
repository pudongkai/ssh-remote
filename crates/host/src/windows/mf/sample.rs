//! Encoder input samples that wrap a texture without copying it.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use windows::core::{implement, Interface, Ref};
use windows::Win32::Foundation::E_NOTIMPL;
use windows::Win32::Media::MediaFoundation::{IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFSample};

use super::api::MediaFoundation;
use crate::video::{yuv420_len, GpuPicture};
use crate::windows::gpu::Nv12Texture;

/// Keeps a picture out of its pool until the encoder has released the sample
/// made from it, which may be after the sample's output arrived.
#[implement(IMFAsyncCallback)]
struct PictureHold(Mutex<Option<Arc<dyn GpuPicture>>>);

impl IMFAsyncCallback_Impl for PictureHold_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        // The documented way to ask for the default behaviour.
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, _result: Ref<IMFAsyncResult>) -> windows::core::Result<()> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        Ok(())
    }
}

/// The `Nv12Texture` behind a frame's picture.
pub fn texture_of(picture: &Arc<dyn GpuPicture>) -> Result<&Nv12Texture> {
    picture.as_any().downcast_ref().context("picture is not a D3D11 texture")
}

/// A sample of `picture` shown at `time` for `duration` (100 ns units).
pub fn input_sample(mf: &MediaFoundation, picture: &Arc<dyn GpuPicture>, time: i64, duration: i64) -> Result<IMFSample> {
    let texture = texture_of(picture)?;
    let buffer = mf.surface_buffer(texture.texture())?;
    let (width, height) = texture.size();
    let tracked = mf.tracked_sample()?;
    let hold: IMFAsyncCallback = PictureHold(Mutex::new(Some(picture.clone()))).into();
    // SAFETY: valid objects; the sample takes its own references.
    unsafe {
        // Encoders treat a buffer without a length as empty.
        buffer.SetCurrentLength(yuv420_len(width, height) as u32)?;
        tracked.SetAllocator(&hold, None).context("track sample")?;
        let sample: IMFSample = tracked.cast()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}
