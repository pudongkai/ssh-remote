//! Picks a wgpu adapter for a window.
//!
//! On Windows the OpenGL backend is left out of the first attempt: creating a
//! GL instance loads the vendor OpenGL driver, which on some machines (hybrid
//! graphics laptops, old or broken drivers) fails in its DLL init and shows a
//! system "Load library failed with error 1114" box before wgpu can fall back.
//! Vulkan is tried only after DX12 for the same reason: creating a Vulkan
//! instance loads the vendor Vulkan driver, and some Intel drivers crash the
//! process inside it. DX12 covers practically every Windows 10/11 machine;
//! GL is only tried when neither gives an adapter. `WGPU_BACKEND` still
//! overrides the choice.

use std::sync::Arc;

use anyhow::{Context, Result};
use winit::window::Window;

pub struct GpuTarget {
    pub surface: wgpu::Surface<'static>,
    pub adapter: wgpu::Adapter,
}

pub fn request_adapter(window: &Arc<Window>) -> Result<GpuTarget> {
    let mut last_err = None;
    for backends in backend_attempts() {
        match try_backends(window, backends) {
            Ok(target) => {
                tracing::info!(adapter = ?target.adapter.get_info(), "gpu adapter");
                return Ok(target);
            }
            Err(e) => {
                tracing::warn!(?backends, error = %format!("{e:#}"), "no gpu adapter");
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no GPU adapter")))
}

fn try_backends(window: &Arc<Window>, backends: wgpu::Backends) -> Result<GpuTarget> {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backends;
    let instance = wgpu::Instance::new(desc.with_env());
    let surface = instance.create_surface(window.clone()).context("create surface")?;
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: Some(&surface),
        ..Default::default()
    }))
    .context("no GPU adapter")?;
    Ok(GpuTarget { surface, adapter })
}

fn backend_attempts() -> Vec<wgpu::Backends> {
    if std::env::var_os("WGPU_BACKEND").is_some() || !cfg!(windows) {
        return vec![wgpu::Backends::all()];
    }
    vec![wgpu::Backends::DX12, wgpu::Backends::VULKAN, wgpu::Backends::GL]
}
