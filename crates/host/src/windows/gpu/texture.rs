//! NV12 textures reused from a small pool, and reading them back to memory.

use std::any::Any;
use std::sync::{Arc, Mutex};

use anyhow::{bail, ensure, Context, Result};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_VIDEO_ENCODER, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

use super::Converter;
use crate::video::{GpuPicture, GpuScaler, RawFrame};

/// Enough for the one being written, the one waiting in the slot, the encoder
/// thread's last frame and a few still held by the encoder.
const POOL_LIMIT: usize = 8;

/// A single-sample 2D texture without mipmaps.
pub fn texture_desc(width: u32, height: u32, format: DXGI_FORMAT, usage: D3D11_USAGE, bind: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: if usage == D3D11_USAGE_STAGING { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
        MiscFlags: 0,
    }
}

pub fn create_texture(device: &ID3D11Device, desc: &D3D11_TEXTURE2D_DESC) -> windows::core::Result<ID3D11Texture2D> {
    let mut texture = None;
    // SAFETY: valid description and out-pointer.
    unsafe { device.CreateTexture2D(desc, None, Some(&mut texture)) }?;
    texture.ok_or_else(|| windows::Win32::Foundation::E_FAIL.into())
}

/// CPU-readable NV12 texture shared by a pool's textures.
#[derive(Default)]
struct ReadBack(Mutex<Option<ID3D11Texture2D>>);

/// An NV12 picture in graphics memory.
pub struct Nv12Texture {
    device: ID3D11Device,
    texture: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
    width: u32,
    height: u32,
    read_back: Arc<ReadBack>,
}

impl Nv12Texture {
    /// `picture` as a texture, unless it is in other memory.
    pub fn from_picture(picture: &dyn GpuPicture) -> Result<&Self> {
        picture.as_any().downcast_ref().context("picture is not a D3D11 texture")
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    /// For the video processor to write into.
    pub fn view(&self) -> &ID3D11VideoProcessorOutputView {
        &self.view
    }

    /// Packed NV12 of a mapped staging copy.
    fn pack(&self, mapped: &D3D11_MAPPED_SUBRESOURCE) -> Result<Vec<u8>> {
        ensure!(!mapped.pData.is_null(), "mapped texture has no data");
        let (w, h, stride) = (self.width as usize, self.height as usize, mapped.RowPitch as usize);
        ensure!(stride >= w, "row pitch {stride} smaller than width {w}");
        let luma = stride * h;
        // SAFETY: a mapped NV12 texture holds `h` luma rows followed by `h / 2`
        // chroma rows, all `RowPitch` bytes apart, valid until Unmap.
        let data = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, luma + stride * (h / 2 - 1) + w) };
        let (y, uv) = data.split_at(luma);
        Ok(RawFrame::from_nv12_planes(self.width, self.height, (y, stride), (uv, stride), 0)?.data)
    }
}

impl GpuPicture for Nv12Texture {
    fn read_nv12(&self) -> Result<Vec<u8>> {
        let mut staging = self.read_back.0.lock().unwrap_or_else(|e| e.into_inner());
        if staging.is_none() {
            let desc = texture_desc(self.width, self.height, DXGI_FORMAT_NV12, D3D11_USAGE_STAGING, 0);
            *staging = Some(create_texture(&self.device, &desc).context("create NV12 staging texture")?);
        }
        let staging = staging.as_ref().context("no NV12 staging texture")?;
        let context = immediate_context(&self.device)?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures belong to this device and have the same size
        // and format; the staging one is CPU-readable.
        unsafe {
            context.CopyResource(staging, &self.texture);
            context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).context("map NV12 texture")?;
        }
        let packed = self.pack(&mapped);
        // SAFETY: mapped above; `packed` holds no reference into the mapping.
        unsafe { context.Unmap(staging, 0) };
        packed
    }

    fn scaler(&self, width: u32, height: u32) -> Result<Box<dyn GpuScaler>> {
        Ok(Box::new(Converter::for_nv12(&self.device, self.size(), (width, height))?))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub fn immediate_context(device: &ID3D11Device) -> Result<ID3D11DeviceContext> {
    // SAFETY: valid device.
    unsafe { device.GetImmediateContext() }.context("get immediate context")
}

/// Makes the output view of a new texture.
pub type ViewFactory = Box<dyn Fn(&ID3D11Texture2D) -> Result<ID3D11VideoProcessorOutputView> + Send>;

/// Textures of one size. One is reused only after everyone else dropped it,
/// so a picture is never overwritten while the encoder still reads it.
pub struct TexturePool {
    device: ID3D11Device,
    width: u32,
    height: u32,
    view_for: ViewFactory,
    textures: Vec<Arc<Nv12Texture>>,
    read_back: Arc<ReadBack>,
}

impl TexturePool {
    pub fn new(device: ID3D11Device, width: u32, height: u32, view_for: ViewFactory) -> Self {
        TexturePool { device, width, height, view_for, textures: Vec::new(), read_back: Arc::default() }
    }

    /// A texture nobody else holds.
    pub fn take(&mut self) -> Result<Arc<Nv12Texture>> {
        if let Some(free) = self.textures.iter_mut().find_map(|t| Arc::get_mut(t).is_some().then(|| t.clone())) {
            return Ok(free);
        }
        if self.textures.len() >= POOL_LIMIT {
            bail!("all {POOL_LIMIT} NV12 textures are in use");
        }
        let texture = self.create()?;
        self.textures.push(texture.clone());
        Ok(texture)
    }

    fn create(&self) -> Result<Arc<Nv12Texture>> {
        let (render, encode) = (D3D11_BIND_RENDER_TARGET.0 as u32, D3D11_BIND_VIDEO_ENCODER.0 as u32);
        let with_bind = |bind| create_texture(&self.device, &texture_desc(self.width, self.height, DXGI_FORMAT_NV12, D3D11_USAGE_DEFAULT, bind));
        let texture = with_bind(render | encode)
            .or_else(|e| {
                tracing::debug!(error = %e, "NV12 texture without the video encoder flag");
                with_bind(render)
            })
            .context("create NV12 texture")?;
        let view = (self.view_for)(&texture)?;
        let (device, read_back) = (self.device.clone(), self.read_back.clone());
        Ok(Arc::new(Nv12Texture { device, texture, view, width: self.width, height: self.height, read_back }))
    }
}
