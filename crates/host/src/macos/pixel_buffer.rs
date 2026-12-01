//! Copies an NV12 CVPixelBuffer into a packed `RawFrame`.

use objc2_core_video::{
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as FORMAT_420V, kCVReturnSuccess, CVPixelBuffer,
    CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};

use crate::video::RawFrame;

#[derive(Debug)]
pub enum Error {
    /// The buffer is not `420v`; carries its FourCC.
    Format(u32),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Other(e)
    }
}

/// Printable FourCC (`420v`, `BGRA`, ...).
pub fn fourcc(code: u32) -> String {
    code.to_be_bytes().iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '?' }).collect()
}

/// Keeps the base address locked read-only until dropped.
struct ReadLock<'a>(&'a CVPixelBuffer);

impl<'a> ReadLock<'a> {
    fn new(buffer: &'a CVPixelBuffer) -> anyhow::Result<Self> {
        // SAFETY: valid pixel buffer; balanced by the unlock in Drop.
        let rc = unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) };
        anyhow::ensure!(rc == kCVReturnSuccess, "lock pixel buffer failed: {rc}");
        Ok(ReadLock(buffer))
    }

    /// One locked plane as a byte slice of `bytes_per_row * rows`, plus its stride.
    fn plane(&self, index: usize) -> anyhow::Result<(&[u8], usize)> {
        let base = CVPixelBufferGetBaseAddressOfPlane(self.0, index);
        anyhow::ensure!(!base.is_null(), "plane {index} has no base address");
        let stride = CVPixelBufferGetBytesPerRowOfPlane(self.0, index);
        let rows = CVPixelBufferGetHeightOfPlane(self.0, index);
        // SAFETY: the base address is locked for reading while `self` lives, and
        // CoreVideo guarantees `stride * rows` readable bytes for the plane.
        let data = unsafe { std::slice::from_raw_parts(base.cast::<u8>(), stride * rows) };
        Ok((data, stride))
    }
}

impl Drop for ReadLock<'_> {
    fn drop(&mut self) {
        // SAFETY: paired with the successful lock in `new`.
        unsafe { CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags::ReadOnly) };
    }
}

/// Packs a `420v` buffer into an NV12 frame, cropping odd sizes to even.
pub fn to_nv12_frame(buffer: &CVPixelBuffer, capture_ts_us: u64) -> Result<RawFrame, Error> {
    let format = CVPixelBufferGetPixelFormatType(buffer);
    if format != FORMAT_420V || CVPixelBufferGetPlaneCount(buffer) != 2 {
        return Err(Error::Format(format));
    }
    let width = (CVPixelBufferGetWidth(buffer) as u32) & !1;
    let height = (CVPixelBufferGetHeight(buffer) as u32) & !1;
    let lock = ReadLock::new(buffer)?;
    let frame = RawFrame::from_nv12_planes(width, height, lock.plane(0)?, lock.plane(1)?, capture_ts_us)?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_fourcc() {
        assert_eq!(fourcc(FORMAT_420V), "420v");
        assert_eq!(fourcc(0x0102_4142), "??AB");
    }
}
