//! Desktop image or NV12 texture -> NV12 texture at the output size with the
//! D3D11 video processor. Colours match `convert.rs`: BT.601 limited range.

use std::mem::ManuallyDrop;
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_BOX, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CAPS, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION, D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT,
    D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_ROTATION, D3D11_VIDEO_PROCESSOR_ROTATION_180, D3D11_VIDEO_PROCESSOR_ROTATION_270,
    D3D11_VIDEO_PROCESSOR_ROTATION_90, D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601, DXGI_FORMAT,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL,
};

use super::texture::{create_texture, immediate_context, texture_desc, Nv12Texture, TexturePool};
use crate::video::{GpuPicture, GpuScaler};
use crate::windows::convert::Rotation;

/// What a converter reads.
#[derive(Debug, Clone, Copy)]
enum Input {
    /// BGRA desktop images, turned as given.
    Desktop(Rotation),
    /// Upright pictures another converter made.
    Nv12,
}

impl Input {
    fn rotation(self) -> Rotation {
        match self {
            Input::Desktop(rotation) => rotation,
            Input::Nv12 => Rotation::Identity,
        }
    }

    fn format(self) -> DXGI_FORMAT {
        match self {
            Input::Desktop(_) => DXGI_FORMAT_B8G8R8A8_UNORM,
            Input::Nv12 => DXGI_FORMAT_NV12,
        }
    }

    fn color_space(self) -> DXGI_COLOR_SPACE_TYPE {
        match self {
            Input::Desktop(_) => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            Input::Nv12 => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
        }
    }
}

/// Converts images of one kind and size. Converters on different threads may
/// share a device with multithread protection (see `create_device`): all
/// settings belong to a converter's own processor, and the device runs the
/// commands of all threads in the order they were issued.
pub struct Converter {
    device: ID3D11Device,
    device_context: ID3D11DeviceContext,
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// Own copy of the input image, for graphics cards whose video processor
    /// cannot read the original.
    copy: Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    input: Input,
    src: (u32, u32),
    dst: (u32, u32),
    pool: TexturePool,
}

impl Converter {
    /// For BGRA images of `src` size turned by `rotation`, scaled to `dst`
    /// (upright, both even). Fails when the graphics card cannot do it.
    pub fn new(device: &ID3D11Device, src: (u32, u32), rotation: Rotation, dst: (u32, u32)) -> Result<Self> {
        Self::with_input(device, Input::Desktop(rotation), src, dst)
    }

    /// For NV12 textures of `src` size, scaled to `dst` (both even).
    pub fn for_nv12(device: &ID3D11Device, src: (u32, u32), dst: (u32, u32)) -> Result<Self> {
        Self::with_input(device, Input::Nv12, src, dst)
    }

    fn with_input(device: &ID3D11Device, input: Input, src: (u32, u32), dst: (u32, u32)) -> Result<Self> {
        let video: ID3D11VideoDevice = device.cast().context("no video device")?;
        let device_context = immediate_context(device)?;
        let context: ID3D11VideoContext1 = device_context.cast().context("no colour space support")?;
        let enumerator = enumerator(&video, src, dst)?;
        check_support(&enumerator, input)?;
        // SAFETY: valid enumerator; conversion 0 always exists.
        let processor = unsafe { video.CreateVideoProcessor(&enumerator, 0) }.context("create video processor")?;
        configure(&context, &processor, input, src, dst);
        let (view_video, view_enumerator) = (video.clone(), enumerator.clone());
        let view_for = Box::new(move |texture: &ID3D11Texture2D| output_view(&view_video, &view_enumerator, texture));
        let mut pool = TexturePool::new(device.clone(), dst.0, dst.1, view_for);
        // Finds out now whether NV12 output textures work at all.
        pool.take()?;
        let device = device.clone();
        Ok(Converter { device, device_context, video, context, enumerator, processor, copy: None, input, src, dst, pool })
    }

    /// Converts `image`, a texture of the converter's input format and size,
    /// into a free texture. The work is submitted in order, so a duplicated desktop
    /// texture may be released right after.
    pub fn convert(&mut self, image: &ID3D11Texture2D) -> Result<Arc<Nv12Texture>> {
        let output = self.pool.take()?;
        let input = self.input_for(image)?;
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(input)),
            ..Default::default()
        };
        // SAFETY: processor, views and context belong to one device; the
        // stream's input view lives until after the call.
        let result = unsafe { self.context.VideoProcessorBlt(&self.processor, output.view(), 0, std::slice::from_ref(&stream)) };
        // SAFETY: set above and not used again.
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        result.context("VideoProcessorBlt")?;
        Ok(output)
    }

    /// A view of `image` itself, or of a copy when it lacks the bind flags the
    /// video processor needs.
    fn input_for(&mut self, image: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView> {
        if self.copy.is_none() {
            match input_view(&self.video, &self.enumerator, image) {
                Ok(view) => return Ok(view),
                Err(e) => tracing::info!(input = ?self.input, error = format!("{e:#}"), "copying images before conversion"),
            }
            let bind = D3D11_BIND_RENDER_TARGET.0 as u32;
            let desc = texture_desc(self.src.0, self.src.1, self.input.format(), D3D11_USAGE_DEFAULT, bind);
            let texture = create_texture(&self.device, &desc).context("create input copy texture")?;
            let view = input_view(&self.video, &self.enumerator, &texture)?;
            self.copy = Some((texture, view));
        }
        let (texture, view) = self.copy.as_ref().context("no copy texture")?;
        // SAFETY: both textures belong to this device and have the same size and format.
        unsafe { self.device_context.CopyResource(texture, image) };
        Ok(view.clone())
    }
}

impl GpuScaler for Converter {
    fn accepts(&self, picture: &dyn GpuPicture) -> bool {
        matches!(self.input, Input::Nv12)
            && Nv12Texture::from_picture(picture).is_ok_and(|t| *t.device() == self.device && t.size() == self.src)
    }

    fn scale(&mut self, picture: &dyn GpuPicture) -> Result<Arc<dyn GpuPicture>> {
        ensure!(self.accepts(picture), "picture of another device, size or kind");
        Ok(self.convert(Nv12Texture::from_picture(picture)?.texture())?)
    }

    fn copy_rows(&self, from: &dyn GpuPicture, to: &dyn GpuPicture, rows: u32) -> Result<()> {
        let (from, to) = (Nv12Texture::from_picture(from)?, Nv12Texture::from_picture(to)?);
        let (width, height) = self.dst;
        ensure!(rows.is_multiple_of(2) && rows <= height, "cannot copy {rows} of {height} rows");
        for texture in [from, to] {
            ensure!(*texture.device() == self.device && texture.size() == self.dst, "picture of another device or size");
        }
        if rows == 0 {
            return Ok(());
        }
        // In luma pixels; the chroma rows that belong to them are copied too.
        let top = D3D11_BOX { left: 0, top: 0, front: 0, right: width, bottom: rows, back: 1 };
        // SAFETY: both NV12 textures belong to this device and are of the same
        // size, which contains the box; its sides are even as NV12 requires.
        unsafe { self.device_context.CopySubresourceRegion(to.texture(), 0, 0, 0, 0, from.texture(), 0, Some(&top)) };
        Ok(())
    }
}

fn enumerator(video: &ID3D11VideoDevice, src: (u32, u32), dst: (u32, u32)) -> Result<ID3D11VideoProcessorEnumerator> {
    let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
    let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: rate,
        InputWidth: src.0,
        InputHeight: src.1,
        OutputFrameRate: rate,
        OutputWidth: dst.0,
        OutputHeight: dst.1,
        Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    };
    // SAFETY: valid description.
    unsafe { video.CreateVideoProcessorEnumerator(&content) }.context("create video processor enumerator")
}

fn check_support(enumerator: &ID3D11VideoProcessorEnumerator, input: Input) -> Result<()> {
    let needed = [
        ("input", input.format(), D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT),
        ("output", DXGI_FORMAT_NV12, D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT),
    ];
    for (direction, format, flag) in needed {
        // SAFETY: valid enumerator.
        let support = unsafe { enumerator.CheckVideoProcessorFormat(format) }.context("check video processor format")?;
        ensure!(support & flag.0 as u32 != 0, "video processor does not support {format:?} {direction}");
    }
    if input.rotation() != Rotation::Identity {
        let mut caps = D3D11_VIDEO_PROCESSOR_CAPS::default();
        // SAFETY: valid enumerator and out-pointer.
        unsafe { enumerator.GetVideoProcessorCaps(&mut caps) }.context("get video processor caps")?;
        if caps.FeatureCaps & D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION.0 as u32 == 0 {
            bail!("video processor cannot rotate");
        }
    }
    Ok(())
}

fn configure(context: &ID3D11VideoContext1, processor: &ID3D11VideoProcessor, input: Input, src: (u32, u32), dst: (u32, u32)) {
    let rotation = input.rotation();
    let (source, target) = (full_rect(src), full_rect(dst));
    // SAFETY: context and processor belong to one device; the rectangles
    // outlive the calls, which copy them.
    unsafe {
        context.VideoProcessorSetStreamFrameFormat(processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        // Off: the driver would otherwise apply its own picture enhancements.
        context.VideoProcessorSetStreamAutoProcessingMode(processor, 0, false);
        context.VideoProcessorSetStreamRotation(processor, 0, rotation != Rotation::Identity, d3d_rotation(rotation));
        context.VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&source));
        context.VideoProcessorSetStreamDestRect(processor, 0, true, Some(&target));
        context.VideoProcessorSetOutputTargetRect(processor, true, Some(&target));
        context.VideoProcessorSetStreamColorSpace1(processor, 0, input.color_space());
        context.VideoProcessorSetOutputColorSpace1(processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601);
    }
}

fn full_rect((width, height): (u32, u32)) -> RECT {
    RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 }
}

fn d3d_rotation(rotation: Rotation) -> D3D11_VIDEO_PROCESSOR_ROTATION {
    match rotation {
        Rotation::Identity => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
        Rotation::Rotate90 => D3D11_VIDEO_PROCESSOR_ROTATION_90,
        Rotation::Rotate180 => D3D11_VIDEO_PROCESSOR_ROTATION_180,
        Rotation::Rotate270 => D3D11_VIDEO_PROCESSOR_ROTATION_270,
    }
}

fn input_view(
    video: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
    texture: &ID3D11Texture2D,
) -> Result<ID3D11VideoProcessorInputView> {
    // Mip level 0 of the texture's own format.
    let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default() };
    let mut view = None;
    // SAFETY: valid objects of one device and out-pointer.
    unsafe { video.CreateVideoProcessorInputView(texture, enumerator, &desc, Some(&mut view)) }.context("create input view")?;
    view.context("no input view")
}

fn output_view(
    video: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
    texture: &ID3D11Texture2D,
) -> Result<ID3D11VideoProcessorOutputView> {
    let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() };
    let mut view = None;
    // SAFETY: valid objects of one device and out-pointer.
    unsafe { video.CreateVideoProcessorOutputView(texture, enumerator, &desc, Some(&mut view)) }.context("create output view")?;
    view.context("no output view")
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{bgra_texture, device_or_skip};
    use super::*;
    use fast_image_resize::images::{Image, ImageRef};
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
    use openh264::decoder::Decoder;
    use windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE;

    use crate::video::test_support::{luma_psnr, text_page_luma};
    use crate::video::{target_bitrate, EncoderSettings, PixelFormat, RawFrame};
    use crate::windows::convert::{bgra_to_i420, Bgra};
    use crate::windows::mf::hardware_encoder;

    type Color = fn(u32, u32, u32, u32) -> [u8; 3];

    fn image((w, h): (u32, u32), color: Color) -> Vec<u8> {
        (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| {
            let [r, g, b] = color(x, y, w, h);
            [b, g, r, 255]
        }).collect()
    }

    /// Converts on the GPU and on the CPU; returns the mean and largest
    /// difference of each plane.
    fn compare(src: (u32, u32), rotation: Rotation, dst: (u32, u32), color: Color) -> Option<[(f64, u8); 3]> {
        let device = device_or_skip()?;
        let bgra = image(src, color);
        let mut converter = Converter::new(&device, src, rotation, dst).unwrap();
        let image = bgra_texture(&device, src, D3D11_BIND_RENDER_TARGET.0 as u32, &bgra);
        let nv12 = converter.convert(&image).unwrap().read_nv12().unwrap();
        let gpu = RawFrame::new(dst.0, dst.1, PixelFormat::Nv12, nv12, 0).unwrap();
        let cpu = bgra_to_i420(Bgra::new(&bgra, src.0 as usize * 4, src.0, src.1).unwrap(), rotation, dst.0, dst.1).unwrap();
        let gpu = gpu.to_i420().unwrap();
        let luma = (dst.0 * dst.1) as usize;
        Some([0..luma, luma..luma + luma / 4, luma + luma / 4..luma + luma / 2].map(|range| {
            let diffs = gpu[range.clone()].iter().zip(&cpu.data[range]).map(|(a, b)| a.abs_diff(*b));
            let len = diffs.len() as f64;
            (diffs.clone().map(f64::from).sum::<f64>() / len, diffs.max().unwrap_or(0))
        }))
    }

    #[test]
    fn solid_colours_match_the_cpu_conversion() {
        let colors: [Color; 6] = [
            |_, _, _, _| [0, 0, 0],
            |_, _, _, _| [255, 255, 255],
            |_, _, _, _| [255, 0, 0],
            |_, _, _, _| [0, 255, 0],
            |_, _, _, _| [0, 0, 255],
            |_, _, _, _| [90, 140, 200],
        ];
        for (i, color) in colors.into_iter().enumerate() {
            let Some(diffs) = compare((640, 480), Rotation::Identity, (320, 240), color) else { return };
            assert!(diffs.iter().all(|(_, max)| *max <= 3), "colour {i}: {diffs:?}");
        }
    }

    /// Each corner has its own colour, so a wrong turn shows.
    fn quadrants(x: u32, y: u32, w: u32, h: u32) -> [u8; 3] {
        match (x < w / 2, y < h / 2) {
            (true, true) => [220, 40, 40],
            (false, true) => [40, 200, 60],
            (true, false) => [50, 60, 210],
            (false, false) => [230, 230, 90],
        }
    }

    #[test]
    fn rotations_match_the_cpu_conversion() {
        for rotation in [Rotation::Identity, Rotation::Rotate90, Rotation::Rotate180, Rotation::Rotate270] {
            let dst = rotation.upright_size(640, 360);
            let Some(diffs) = compare((1280, 720), rotation, dst, quadrants) else { return };
            assert!(diffs.iter().all(|(mean, _)| *mean < 2.0), "{rotation:?}: {diffs:?}");
        }
    }

    /// Turned desktops at the output size a connection really uses.
    #[test]
    fn rotations_match_at_desktop_sizes() {
        for src in [(3840, 2160), (1366, 768)] {
            for rotation in [Rotation::Identity, Rotation::Rotate90, Rotation::Rotate180, Rotation::Rotate270] {
                let (w, h) = rotation.upright_size(src.0, src.1);
                let dst = crate::video::output_size(w, h, 1.0, 2560);
                assert!(dst.0.is_multiple_of(2) && dst.1.is_multiple_of(2), "{dst:?}");
                let Some(diffs) = compare(src, rotation, dst, quadrants) else { return };
                assert!(diffs.iter().all(|(mean, _)| *mean < 2.0), "{src:?} {rotation:?} -> {dst:?}: {diffs:?}");
            }
        }
    }

    #[test]
    fn gradients_match_at_desktop_sizes() {
        let gradient: Color = |x, y, w, h| [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) * 255 / (w + h)) as u8];
        for (src, dst) in [((3840, 2160), (2560, 1440)), ((3840, 2160), (1920, 1080)), ((1366, 768), (1366, 768))] {
            let Some(diffs) = compare(src, Rotation::Identity, dst, gradient) else { return };
            assert!(diffs.iter().all(|(mean, _)| *mean < 2.0), "{src:?} -> {dst:?}: {diffs:?}");
        }
    }

    #[test]
    fn textures_in_use_are_never_reused() {
        let Some(device) = device_or_skip() else { return };
        let mut converter = Converter::new(&device, (64, 64), Rotation::Identity, (64, 64)).unwrap();
        let image = bgra_texture(&device, (64, 64), D3D11_BIND_RENDER_TARGET.0 as u32, &[128; 64 * 64 * 4]);
        let mut held: Vec<_> = (0..8).map(|_| converter.convert(&image).unwrap()).collect();
        for (i, a) in held.iter().enumerate() {
            assert!(held[i + 1..].iter().all(|b| !Arc::ptr_eq(a, b)));
        }
        assert!(converter.convert(&image).is_err(), "pool is full");
        let released = Arc::as_ptr(&held.pop().unwrap());
        assert_eq!(Arc::as_ptr(&converter.convert(&image).unwrap()), released);
    }

    /// A texture that only shaders may read goes through the copy, or is read
    /// directly where the driver allows it.
    #[test]
    fn images_without_the_usual_bind_flags_convert_too() {
        let Some(device) = device_or_skip() else { return };
        let mut converter = Converter::new(&device, (64, 64), Rotation::Identity, (64, 64)).unwrap();
        let image = bgra_texture(&device, (64, 64), D3D11_BIND_SHADER_RESOURCE.0 as u32, &[255; 64 * 64 * 4]);
        for _ in 0..2 {
            let nv12 = converter.convert(&image).unwrap().read_nv12().unwrap();
            assert!(nv12[..64 * 64].iter().all(|y| y.abs_diff(235) <= 3), "white expected");
        }
    }

    /// Source sizes of the scaling tests, one not a multiple of 16.
    const SOURCES: [(u32, u32); 2] = [(2560, 1440), (1366, 768)];

    fn even(size: (u32, u32), scale: f64) -> (u32, u32) {
        let side = |length: u32| (f64::from(length) * scale / 2.0) as u32 * 2;
        (side(size.0), side(size.1))
    }

    /// An NV12 picture as screen capture makes it.
    fn captured(device: &ID3D11Device, size: (u32, u32), bgra: &[u8]) -> Arc<Nv12Texture> {
        let image = bgra_texture(device, size, D3D11_BIND_RENDER_TARGET.0 as u32, bgra);
        Converter::new(device, size, Rotation::Identity, size).unwrap().convert(&image).unwrap()
    }

    fn solid(device: &ID3D11Device, size: (u32, u32), bgra: [u8; 4]) -> Arc<Nv12Texture> {
        captured(device, size, &bgra.repeat((size.0 * size.1) as usize))
    }

    /// Scales packed NV12 on the CPU.
    fn scale_nv12(nv12: &[u8], src: (u32, u32), dst: (u32, u32)) -> Vec<u8> {
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
        let (luma, chroma) = nv12.split_at((src.0 * src.1) as usize);
        let planes = [(luma, PixelType::U8, 1), (chroma, PixelType::U8x2, 2)];
        planes.into_iter().flat_map(|(plane, pixel, divisor)| {
            let from = ImageRef::new(src.0 / divisor, src.1 / divisor, plane, pixel).unwrap();
            let mut to = Image::new(dst.0 / divisor, dst.1 / divisor, pixel);
            Resizer::new().resize(&from, &mut to, &options).unwrap();
            to.into_vec()
        }).collect()
    }

    fn mean_difference(a: &[u8], b: &[u8]) -> f64 {
        let sum: u64 = a.iter().zip(b).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        sum as f64 / a.len().min(b.len()) as f64
    }

    /// Scales on the GPU and checks the result against the CPU's.
    fn scale_and_compare(picture: &dyn GpuPicture, src: (u32, u32), dst: (u32, u32)) -> Arc<dyn GpuPicture> {
        let mut scaler = picture.scaler(dst.0, dst.1).unwrap();
        assert!(scaler.accepts(picture));
        let scaled = scaler.scale(picture).unwrap();
        let gpu = scaled.read_nv12().unwrap();
        let cpu = scale_nv12(&picture.read_nv12().unwrap(), src, dst);
        assert_eq!(gpu.len(), cpu.len());
        let luma = (dst.0 * dst.1) as usize;
        for (plane, range) in [("luma", 0..luma), ("chroma", luma..gpu.len())] {
            let mean = mean_difference(&gpu[range.clone()], &cpu[range]);
            assert!(mean < 2.0, "{src:?} -> {dst:?} {plane}: mean difference {mean:.2}");
        }
        scaled
    }

    #[test]
    fn nv12_scaled_down_and_up_matches_the_cpu() {
        let Some(device) = device_or_skip() else { return };
        let gradient: Color = |x, y, w, h| [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) * 255 / (w + h)) as u8];
        for src in SOURCES {
            for color in [gradient, quadrants] {
                let picture = captured(&device, src, &image(src, color));
                for scale in [0.75, 0.5] {
                    let small = even(src, scale);
                    let scaled = scale_and_compare(&*picture, src, small);
                    scale_and_compare(&*scaled, small, src);
                }
            }
        }
    }

    /// Fine detail shows a shift that gradients hide.
    #[test]
    fn scaled_text_keeps_its_place() {
        let Some(device) = device_or_skip() else { return };
        for src in SOURCES {
            let bgra: Vec<u8> = text_page_luma(src.0, src.1, 0).into_iter().flat_map(|v| [v, v, v, 255]).collect();
            let picture = captured(&device, src, &bgra);
            for scale in [0.75, 0.5] {
                let dst = even(src, scale);
                let (width, luma) = (dst.0 as usize, (dst.0 * dst.1) as usize);
                let gpu = picture.scaler(dst.0, dst.1).unwrap().scale(&*picture).unwrap().read_nv12().unwrap();
                let cpu = scale_nv12(&picture.read_nv12().unwrap(), src, dst);
                let (gpu, cpu) = (&gpu[..luma], &cpu[..luma]);
                let in_place = mean_difference(gpu, cpu);
                let moved = [(1, 0), (0, 1), (width, 0), (0, width)].map(|(a, b)| mean_difference(&gpu[a..], &cpu[b..]));
                println!("{src:?} -> {dst:?}: {in_place:.2}, moved by one pixel {moved:.2?}");
                assert!(moved.iter().all(|m| in_place < *m), "{src:?} -> {dst:?}: {in_place:.2}, moved {moved:.2?}");
            }
        }
    }

    #[test]
    fn copied_rows_replace_only_the_top() {
        let Some(device) = device_or_skip() else { return };
        for src in SOURCES {
            let (width, height) = even(src, 0.75);
            let [from, to] = [[200, 40, 30, 255], [20, 90, 220, 255]].map(|color| solid(&device, src, color));
            let mut scaler = from.scaler(width, height).unwrap();
            let [from, to] = [from, to].map(|picture| scaler.scale(&*picture).unwrap());
            let (sharp, before) = (from.read_nv12().unwrap(), to.read_nv12().unwrap());
            let luma = (width * height) as usize;
            assert!(sharp[0] != before[0] && sharp[luma..luma + 2] != before[luma..luma + 2]);

            scaler.copy_rows(&*from, &*to, 0).unwrap();
            assert!(to.read_nv12().unwrap() == before, "no rows were asked for");
            for rows in [2, height / 4 * 2, height] {
                scaler.copy_rows(&*from, &*to, rows).unwrap();
                let copied = (width * rows) as usize;
                let expected = [&sharp[..copied], &before[copied..luma], &sharp[luma..luma + copied / 2], &before[luma + copied / 2..]];
                assert!(to.read_nv12().unwrap() == expected.concat(), "{width}x{height}: {rows} rows");
            }
        }
    }

    #[test]
    fn copying_rows_checks_its_arguments() {
        let (Some(device), Some(other)) = (device_or_skip(), device_or_skip()) else { return };
        let (gray, size) = ([128, 128, 128, 255], (64, 64));
        let picture = solid(&device, size, gray);
        let scaler = picture.scaler(64, 64).unwrap();
        scaler.copy_rows(&*picture, &*solid(&device, size, gray), 64).unwrap();
        assert!(scaler.copy_rows(&*picture, &*solid(&device, size, gray), 3).is_err());
        assert!(scaler.copy_rows(&*picture, &*solid(&device, size, gray), 66).is_err());
        assert!(scaler.copy_rows(&*picture, &*solid(&device, (64, 32), gray), 2).is_err());
        assert!(scaler.copy_rows(&*solid(&other, size, gray), &*picture, 2).is_err());
    }

    #[test]
    fn scaler_accepts_only_its_device_and_size() {
        let (Some(device), Some(other)) = (device_or_skip(), device_or_skip()) else { return };
        let gray = [128, 128, 128, 255];
        let picture = solid(&device, (64, 64), gray);
        let mut scaler = picture.scaler(32, 32).unwrap();
        assert!(scaler.accepts(&*picture));
        for wrong in [solid(&other, (64, 64), gray), solid(&device, (64, 32), gray)] {
            assert!(!scaler.accepts(&*wrong) && scaler.scale(&*wrong).is_err());
        }
    }

    /// Capture converts on one thread while the encoder thread scales.
    #[test]
    fn two_threads_share_one_device() {
        let Some(device) = device_or_skip() else { return };
        let size = (1280, 720);
        let (white, dark) = (solid(&device, size, [255; 4]), solid(&device, size, [0, 0, 0, 255]));
        let image = bgra_texture(&device, size, D3D11_BIND_RENDER_TARGET.0 as u32, &[255; 1280 * 720 * 4]);
        let mut capture = Converter::new(&device, size, Rotation::Identity, size).unwrap();
        let mut scaler = dark.scaler(640, 360).unwrap();
        let (expected_white, expected_dark) = (white.read_nv12().unwrap(), scaler.scale(&*dark).unwrap().read_nv12().unwrap());
        std::thread::scope(|scope| {
            scope.spawn(move || {
                for i in 0..100 {
                    assert!(capture.convert(&image).unwrap().read_nv12().unwrap() == expected_white, "captured picture {i}");
                }
            });
            scope.spawn(move || {
                for i in 0..100 {
                    let (from, to) = (scaler.scale(&*dark).unwrap(), scaler.scale(&*dark).unwrap());
                    scaler.copy_rows(&*from, &*to, 180).unwrap();
                    assert!(to.read_nv12().unwrap() == expected_dark, "scaled picture {i}");
                }
            });
        });
    }

    #[test]
    fn scaled_pictures_can_be_encoded() {
        let Some(device) = device_or_skip() else { return };
        for src in SOURCES {
            let (width, height) = even(src, 0.75);
            let picture = captured(&device, src, &image(src, quadrants));
            let scaled = picture.scaler(width, height).unwrap().scale(&*picture).unwrap();
            let frame = RawFrame::on_gpu(width, height, scaled, 0).unwrap();
            let bitrate = target_bitrate(width, height, 30, 0.15);
            let settings = EncoderSettings { width, height, fps: 30, bitrate, max_bitrate: bitrate };
            let mut hardware = match hardware_encoder(&frame, settings) {
                Ok(hardware) => hardware,
                Err(e) => return eprintln!("skipping: no hardware encoder: {e:#}"),
            };
            let encoded = hardware.encoder.encode(&frame, true).unwrap().unwrap();
            let mut decoder = Decoder::new().unwrap();
            let psnr = luma_psnr(&decoder.decode(&encoded.data).unwrap().unwrap(), &frame);
            assert!(psnr > 28.0, "{width}x{height}: luma PSNR {psnr:.1} dB");
        }
    }
}
