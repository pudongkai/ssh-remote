//! Raw (unencoded) frames as produced by capture sources.

use std::any::Any;
use std::borrow::Cow;
use std::sync::Arc;

use anyhow::{ensure, Result};

use super::GpuScaler;

/// Pixel layout of `RawFrame::data`. Both are 4:2:0 with tightly packed planes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Y plane, then U plane, then V plane (each chroma plane `w/2 * h/2`).
    I420,
    /// Y plane, then one interleaved UV plane (`w * h/2`), as ScreenCaptureKit outputs.
    Nv12,
}

/// An NV12 picture that stays in graphics memory.
pub trait GpuPicture: Send + Sync {
    /// Copies the picture to main memory as tightly packed NV12.
    fn read_nv12(&self) -> Result<Vec<u8>>;
    /// Makes a scaler for pictures like this one, in the same memory.
    fn scaler(&self, width: u32, height: u32) -> Result<Box<dyn GpuScaler>>;
    fn as_any(&self) -> &dyn Any;
}

/// One captured picture. Width and height are always even.
#[derive(Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    /// Empty when the picture is in `gpu`.
    pub data: Vec<u8>,
    /// The picture in graphics memory, for sources that keep it there.
    pub gpu: Option<Arc<dyn GpuPicture>>,
    /// Wall-clock capture time (`sshr_proto::time::now_us`).
    pub capture_ts_us: u64,
    /// Only a small part of the screen changed since the previous frame; the
    /// encoder may hold such frames back to limit their rate.
    pub minor_change: bool,
}

impl std::fmt::Debug for RawFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .field("data_len", &self.data.len())
            .field("on_gpu", &self.gpu.is_some())
            .finish()
    }
}

/// Byte size of a packed 4:2:0 picture (same for I420 and NV12).
pub fn yuv420_len(width: u32, height: u32) -> usize {
    let luma = width as usize * height as usize;
    luma + luma / 2
}

impl RawFrame {
    /// A frame whose NV12 picture stays in graphics memory.
    pub fn on_gpu(width: u32, height: u32, picture: Arc<dyn GpuPicture>, capture_ts_us: u64) -> Result<Self> {
        ensure_4_2_0_size(width, height)?;
        let (format, data) = (PixelFormat::Nv12, Vec::new());
        Ok(RawFrame { width, height, format, data, gpu: Some(picture), capture_ts_us, minor_change: false })
    }

    /// Takes the place of `old`, which is never encoded: this frame now carries
    /// its changes too.
    pub fn replace(&mut self, old: &RawFrame) {
        self.minor_change &= old.minor_change;
    }

    /// Validates dimensions and buffer size.
    pub fn new(width: u32, height: u32, format: PixelFormat, data: Vec<u8>, capture_ts_us: u64) -> Result<Self> {
        ensure_4_2_0_size(width, height)?;
        let expected = yuv420_len(width, height);
        ensure!(data.len() == expected, "frame {width}x{height} needs {expected} bytes, got {}", data.len());
        Ok(RawFrame { width, height, format, data, gpu: None, capture_ts_us, minor_change: false })
    }

    /// Builds a packed NV12 frame from strided planes (e.g. a locked CVPixelBuffer).
    pub fn from_nv12_planes(
        width: u32,
        height: u32,
        (y, y_stride): (&[u8], usize),
        (uv, uv_stride): (&[u8], usize),
        capture_ts_us: u64,
    ) -> Result<Self> {
        let (w, h) = (width as usize, height as usize);
        ensure!(y_stride >= w && uv_stride >= w, "stride smaller than width {w}");
        ensure!(y.len() >= y_stride * (h - 1) + w, "luma plane too small");
        ensure!(uv.len() >= uv_stride * (h / 2 - 1) + w, "chroma plane too small");
        let mut data = Vec::with_capacity(yuv420_len(width, height));
        y.chunks(y_stride).take(h).for_each(|row| data.extend_from_slice(&row[..w]));
        uv.chunks(uv_stride).take(h / 2).for_each(|row| data.extend_from_slice(&row[..w]));
        RawFrame::new(width, height, PixelFormat::Nv12, data, capture_ts_us)
    }

    /// The picture as packed I420, read back from graphics memory and
    /// converted from NV12 if needed.
    pub fn to_i420(&self) -> Result<Cow<'_, [u8]>> {
        if let Some(picture) = &self.gpu {
            let nv12 = picture.read_nv12()?;
            let expected = yuv420_len(self.width, self.height);
            ensure!(nv12.len() == expected, "picture read back has {} bytes, expected {expected}", nv12.len());
            return Ok(Cow::Owned(nv12_to_i420(self.width, self.height, &nv12)));
        }
        Ok(match self.format {
            PixelFormat::I420 => Cow::Borrowed(&self.data),
            PixelFormat::Nv12 => Cow::Owned(nv12_to_i420(self.width, self.height, &self.data)),
        })
    }
}

fn ensure_4_2_0_size(width: u32, height: u32) -> Result<()> {
    ensure!(width > 0 && height > 0, "empty frame {width}x{height}");
    ensure!(width.is_multiple_of(2) && height.is_multiple_of(2), "4:2:0 frame needs even size, got {width}x{height}");
    Ok(())
}

/// Picture in main memory standing in for one in graphics memory; `None`
/// fails to read back, as after a device loss.
#[cfg(test)]
pub(crate) struct FakePicture(pub Option<Vec<u8>>);

#[cfg(test)]
impl GpuPicture for FakePicture {
    fn read_nv12(&self) -> Result<Vec<u8>> {
        self.0.clone().ok_or_else(|| anyhow::anyhow!("device removed"))
    }

    fn scaler(&self, _width: u32, _height: u32) -> Result<Box<dyn GpuScaler>> {
        Ok(Box::new(FakeScaler))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Makes pictures that cannot be read back.
#[cfg(test)]
struct FakeScaler;

#[cfg(test)]
impl GpuScaler for FakeScaler {
    fn accepts(&self, _picture: &dyn GpuPicture) -> bool {
        true
    }

    fn scale(&mut self, _picture: &dyn GpuPicture) -> Result<Arc<dyn GpuPicture>> {
        Ok(Arc::new(FakePicture(None)))
    }

    fn copy_rows(&self, _from: &dyn GpuPicture, _to: &dyn GpuPicture, _rows: u32) -> Result<()> {
        Ok(())
    }
}

/// Converts packed NV12 to packed I420 by de-interleaving the chroma plane.
pub fn nv12_to_i420(width: u32, height: u32, nv12: &[u8]) -> Vec<u8> {
    let luma = width as usize * height as usize;
    let chroma = luma / 4;
    let mut out = vec![0u8; luma + 2 * chroma];
    out[..luma].copy_from_slice(&nv12[..luma]);
    let (u, v) = out[luma..].split_at_mut(chroma);
    for (i, [cb, cr]) in nv12[luma..luma + 2 * chroma].as_chunks::<2>().0.iter().enumerate() {
        u[i] = *cb;
        v[i] = *cr;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_converts_to_i420() {
        // 4x2: 8 luma bytes, then 2 interleaved UV pairs.
        let nv12 = vec![1, 2, 3, 4, 5, 6, 7, 8, 10, 20, 11, 21];
        assert_eq!(nv12_to_i420(4, 2, &nv12), vec![1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 20, 21]);
        let frame = RawFrame::new(4, 2, PixelFormat::Nv12, nv12, 0).unwrap();
        assert_eq!(&*frame.to_i420().unwrap(), &[1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 20, 21]);
    }

    #[test]
    fn gpu_picture_is_read_back_as_i420() {
        let on_gpu = |nv12| RawFrame::on_gpu(4, 2, Arc::new(FakePicture(nv12)), 3).unwrap();
        let frame = on_gpu(Some(vec![1, 2, 3, 4, 5, 6, 7, 8, 10, 20, 11, 21]));
        assert!(frame.data.is_empty() && frame.format == PixelFormat::Nv12);
        assert_eq!(&*frame.to_i420().unwrap(), &[1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 20, 21]);
        assert!(on_gpu(None).to_i420().is_err());
        assert!(on_gpu(Some(vec![0; 5])).to_i420().is_err());
        assert!(RawFrame::on_gpu(3, 2, Arc::new(FakePicture(None)), 0).is_err());
    }

    #[test]
    fn rejects_bad_sizes() {
        assert!(RawFrame::new(3, 2, PixelFormat::I420, vec![0; 9], 0).is_err());
        assert!(RawFrame::new(4, 2, PixelFormat::I420, vec![0; 11], 0).is_err());
        assert!(RawFrame::new(0, 0, PixelFormat::I420, vec![], 0).is_err());
    }

    #[test]
    fn packs_strided_nv12_planes() {
        let y = [1, 2, 0, 0, 3, 4, 0, 0];
        let uv = [9, 8, 0, 0];
        let frame = RawFrame::from_nv12_planes(2, 2, (&y, 4), (&uv, 4), 5).unwrap();
        assert_eq!(frame.data, vec![1, 2, 3, 4, 9, 8]);
        assert_eq!(frame.capture_ts_us, 5);
    }
}
