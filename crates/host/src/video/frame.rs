//! Raw (unencoded) frames as produced by capture sources.

use anyhow::{ensure, Result};

/// Pixel layout of `RawFrame::data`. Both are 4:2:0 with tightly packed planes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Y plane, then U plane, then V plane (each chroma plane `w/2 * h/2`).
    I420,
    /// Y plane, then one interleaved UV plane (`w * h/2`), as ScreenCaptureKit outputs.
    Nv12,
}

/// One captured picture. Width and height are always even.
#[derive(Clone, PartialEq, Eq)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub data: Vec<u8>,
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
            .finish()
    }
}

/// Byte size of a packed 4:2:0 picture (same for I420 and NV12).
pub fn yuv420_len(width: u32, height: u32) -> usize {
    let luma = width as usize * height as usize;
    luma + luma / 2
}

impl RawFrame {
    /// Validates dimensions and buffer size.
    pub fn new(width: u32, height: u32, format: PixelFormat, data: Vec<u8>, capture_ts_us: u64) -> Result<Self> {
        ensure!(width > 0 && height > 0, "empty frame {width}x{height}");
        ensure!(width.is_multiple_of(2) && height.is_multiple_of(2), "4:2:0 frame needs even size, got {width}x{height}");
        let expected = yuv420_len(width, height);
        ensure!(data.len() == expected, "frame {width}x{height} needs {expected} bytes, got {}", data.len());
        Ok(RawFrame { width, height, format, data, capture_ts_us, minor_change: false })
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

    /// The picture as packed I420, converting from NV12 if needed.
    pub fn to_i420(&self) -> std::borrow::Cow<'_, [u8]> {
        match self.format {
            PixelFormat::I420 => std::borrow::Cow::Borrowed(&self.data),
            PixelFormat::Nv12 => std::borrow::Cow::Owned(nv12_to_i420(self.width, self.height, &self.data)),
        }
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
        assert_eq!(&*frame.to_i420(), &[1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 20, 21]);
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
