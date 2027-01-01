//! Scales pictures on the encoder thread, in the memory they are in, and
//! mixes sharp rows into blurred pictures.

use std::sync::Arc;

use anyhow::{ensure, Result};
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

use super::{yuv420_len, GpuPicture, PixelFormat, RawFrame};

/// Scales pictures of one size in graphics memory to another size.
pub trait GpuScaler: Send {
    /// Whether the picture is in the memory and of the size this scaler takes.
    fn accepts(&self, picture: &dyn GpuPicture) -> bool;
    /// The scaled picture, which nobody else holds.
    fn scale(&mut self, picture: &dyn GpuPicture) -> Result<Arc<dyn GpuPicture>>;
    /// Copies the top `rows` rows (an even number) of `from` over those of
    /// `to`, a picture made by `scale`. Both have the output size.
    fn copy_rows(&self, from: &dyn GpuPicture, to: &dyn GpuPicture, rows: u32) -> Result<()>;
}

/// Scales frames to one output size.
pub struct Scaler {
    size: (u32, u32),
    resizer: Resizer,
    gpu: Option<Box<dyn GpuScaler>>,
}

impl Scaler {
    pub fn new(size: (u32, u32)) -> Self {
        Scaler { size, resizer: Resizer::new(), gpu: None }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn scale(&mut self, frame: &RawFrame) -> Result<RawFrame> {
        let (width, height) = self.size;
        let mut scaled = match &frame.gpu {
            Some(picture) => {
                let scaler = match self.gpu.take().filter(|s| s.accepts(&**picture)) {
                    Some(scaler) => scaler,
                    None => picture.scaler(width, height)?,
                };
                let scaler = self.gpu.insert(scaler);
                RawFrame::on_gpu(width, height, scaler.scale(&**picture)?, frame.capture_ts_us)?
            }
            None => self.scale_in_memory(frame)?,
        };
        scaled.minor_change = frame.minor_change;
        Ok(scaled)
    }

    fn scale_in_memory(&mut self, frame: &RawFrame) -> Result<RawFrame> {
        let (width, height) = self.size;
        let mut data = vec![0; yuv420_len(width, height)];
        let (mut from, mut to) = (&frame.data[..], &mut data[..]);
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
        for &(pixel, divisor) in planes(frame.format) {
            let (from_w, from_h) = (frame.width / divisor, frame.height / divisor);
            let (to_w, to_h) = (width / divisor, height / divisor);
            let (source, from_rest) = from.split_at(plane_len(from_w, from_h, pixel));
            let (target, to_rest) = to.split_at_mut(plane_len(to_w, to_h, pixel));
            let source = ImageRef::new(from_w, from_h, source, pixel)?;
            let mut target = Image::from_slice_u8(to_w, to_h, target, pixel)?;
            self.resizer.resize(&source, &mut target, &options)?;
            (from, to) = (from_rest, to_rest);
        }
        RawFrame::new(width, height, frame.format, data, frame.capture_ts_us)
    }

    /// Replaces the top `rows` rows (an even number) of `to`, a frame made by
    /// this scaler, with those of `from`.
    fn copy_rows(&self, from: &RawFrame, to: &mut RawFrame, rows: u32) -> Result<()> {
        ensure!((from.width, from.height) == (to.width, to.height) && rows <= to.height, "rows do not match");
        if rows == 0 {
            return Ok(());
        }
        if let (Some(source), Some(target), Some(scaler)) = (&from.gpu, &to.gpu, &self.gpu) {
            return scaler.copy_rows(&**source, &**target, rows);
        }
        ensure!(from.gpu.is_none() && to.gpu.is_none() && from.format == to.format, "pictures in different memory");
        let mut start = 0;
        for &(pixel, divisor) in planes(to.format) {
            let (width, height) = (to.width / divisor, to.height / divisor);
            let copied = start..start + plane_len(width, rows / divisor, pixel);
            to.data[copied.clone()].copy_from_slice(&from.data[copied]);
            start += plane_len(width, height, pixel);
        }
        Ok(())
    }
}

/// Blurs pictures by scaling them down and back up.
pub struct Blur {
    down: Scaler,
    up: Scaler,
}

impl Blur {
    /// For pictures of size `full`, blurred as if scaled up from `small`.
    pub fn new(full: (u32, u32), small: (u32, u32)) -> Self {
        Blur { down: Scaler::new(small), up: Scaler::new(full) }
    }

    pub fn sizes(&self) -> ((u32, u32), (u32, u32)) {
        (self.up.size, self.down.size)
    }

    /// The blurred picture with its top `sharp_rows` rows kept sharp.
    pub fn apply(&mut self, frame: &RawFrame, sharp_rows: u32) -> Result<RawFrame> {
        let small = self.down.scale(frame)?;
        let mut blurred = self.up.scale(&small)?;
        self.up.copy_rows(frame, &mut blurred, sharp_rows)?;
        Ok(blurred)
    }
}

/// Pixel type of each plane and what its sides are divided by.
fn planes(format: PixelFormat) -> &'static [(PixelType, u32)] {
    match format {
        PixelFormat::I420 => &[(PixelType::U8, 1), (PixelType::U8, 2), (PixelType::U8, 2)],
        PixelFormat::Nv12 => &[(PixelType::U8, 1), (PixelType::U8x2, 2)],
    }
}

fn plane_len(width: u32, height: u32, pixel: PixelType) -> usize {
    width as usize * height as usize * pixel.size()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::test_support::text_page;
    use crate::video::FakePicture;

    fn nv12(width: u32, height: u32, luma: u8, chroma: [u8; 2]) -> RawFrame {
        let mut data = vec![luma; (width * height) as usize];
        data.extend(chroma.repeat((width * height / 4) as usize));
        RawFrame::new(width, height, PixelFormat::Nv12, data, 5).unwrap()
    }

    fn as_i420(frame: &RawFrame) -> RawFrame {
        let data = frame.to_i420().unwrap().into_owned();
        RawFrame::new(frame.width, frame.height, PixelFormat::I420, data, frame.capture_ts_us).unwrap()
    }

    #[test]
    fn scales_every_plane_of_both_formats() {
        let frame = RawFrame { minor_change: true, ..nv12(64, 48, 100, [50, 200]) };
        let scaled = Scaler::new((32, 24)).scale(&frame).unwrap();
        assert_eq!(scaled.data, nv12(32, 24, 100, [50, 200]).data);
        assert!(scaled.minor_change && scaled.capture_ts_us == 5);
        let scaled = Scaler::new((48, 36)).scale(&as_i420(&frame)).unwrap();
        assert_eq!(scaled.data, as_i420(&nv12(48, 36, 100, [50, 200])).data);
    }

    #[test]
    fn picture_keeps_its_place_when_scaled_down_and_up() {
        let page = text_page(640, 480, 0);
        let small = Scaler::new((480, 360)).scale(&page).unwrap();
        let restored = Scaler::new((640, 480)).scale(&small).unwrap();
        let error = |shift: usize| -> u64 {
            restored.data[..640 * 400].iter().zip(&page.data[shift..]).map(|(a, b)| u64::from(a.abs_diff(*b))).sum()
        };
        assert!(error(0) * 2 < error(2) && error(0) * 2 < error(640 * 2), "{} {} {}", error(0), error(2), error(1280));
    }

    #[test]
    fn copies_rows_of_every_plane() {
        let (from, to) = (nv12(16, 8, 10, [20, 30]), nv12(16, 8, 110, [120, 130]));
        for (from, mut to) in [(from.clone(), to.clone()), (as_i420(&from), as_i420(&to))] {
            Scaler::new((16, 8)).copy_rows(&from, &mut to, 6).unwrap();
            let i420 = to.to_i420().unwrap();
            let (luma, chroma) = i420.split_at(128);
            let (u, v) = chroma.split_at(32);
            for (plane, copied, kept) in [(luma, 10, 110), (u, 20, 120), (v, 30, 130)] {
                let (top, bottom) = plane.split_at(plane.len() * 3 / 4);
                assert!(top.iter().all(|p| *p == copied) && bottom.iter().all(|p| *p == kept));
            }
        }
    }

    #[test]
    fn pictures_in_graphics_memory_stay_there() {
        let frame = RawFrame::on_gpu(64, 48, Arc::new(FakePicture(None)), 5).unwrap();
        let mut scaler = Scaler::new((32, 24));
        for _ in 0..2 {
            let scaled = scaler.scale(&frame).unwrap();
            assert!(scaled.gpu.is_some() && (scaled.width, scaled.height) == (32, 24));
        }
        let mut scaled = scaler.scale(&frame).unwrap();
        assert!(scaler.copy_rows(&nv12(32, 24, 0, [0, 0]), &mut scaled, 2).is_err());
    }
}
