//! A real graphics device for tests.

use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D, D3D11_USAGE_DEFAULT};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use super::texture::{create_texture, immediate_context, texture_desc};
use crate::windows::capture::create_device;
use crate::windows::displays;

/// A device on the first adapter with a video processor, or `None` (printed
/// as `skipping`) on machines without one.
pub fn device_or_skip() -> Option<ID3D11Device> {
    let adapters = displays::adapters().unwrap_or_default();
    let device = adapters.iter().find_map(|adapter| {
        let created = create_device(adapter).ok()?;
        created.video_error.is_none().then_some(created.device)
    });
    if device.is_none() {
        eprintln!("skipping: no graphics device with video support");
    }
    device
}

/// A texture holding the tightly packed `bgra` image.
pub fn bgra_texture(device: &ID3D11Device, (width, height): (u32, u32), bind: u32, bgra: &[u8]) -> ID3D11Texture2D {
    assert_eq!(bgra.len(), width as usize * height as usize * 4);
    let desc = texture_desc(width, height, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_USAGE_DEFAULT, bind);
    let texture = create_texture(device, &desc).unwrap();
    // SAFETY: `bgra` holds the whole image, `width * 4` bytes per row.
    unsafe { immediate_context(device).unwrap().UpdateSubresource(&texture, 0, None, bgra.as_ptr().cast(), width * 4, 0) };
    texture
}
