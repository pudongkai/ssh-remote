//! A winit window that draws an egui UI with wgpu.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use egui::ViewportId;
use egui_wgpu::{Renderer, RendererOptions, ScreenDescriptor};
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

pub struct EguiWindow {
    window: Arc<Window>,
    ctx: egui::Context,
    state: egui_winit::State,
    gpu: Gpu,
    renderer: Renderer,
}

struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
}

impl EguiWindow {
    pub fn open(event_loop: &ActiveEventLoop, title: &str, size: LogicalSize<f64>) -> Result<Self> {
        let attrs = Window::default_attributes().with_title(title).with_inner_size(size);
        let window = Arc::new(event_loop.create_window(attrs).context("create window")?);
        let gpu = Gpu::new(window.clone())?;
        let renderer = Renderer::new(&gpu.device, gpu.config.format, RendererOptions::default());
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let max_texture = gpu.device.limits().max_texture_dimension_2d as usize;
        let theme = window.theme();
        let state = egui_winit::State::new(ctx.clone(), ViewportId::ROOT, &window, None, theme, Some(max_texture));
        Ok(EguiWindow { window, ctx, state, gpu, renderer })
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    pub fn window(&self) -> &Window {
        &self.window
    }

    pub fn ctx(&self) -> &egui::Context {
        &self.ctx
    }

    pub fn clipboard_text(&mut self) -> Option<String> {
        self.state.clipboard_text()
    }

    /// Whether copy, cut and paste shortcuts arrive as clipboard events
    /// (the default) or as plain keys.
    pub fn set_clipboard_shortcuts(&mut self, enabled: bool) {
        self.state.set_clipboard_shortcuts(enabled);
    }

    /// Feeds a window event to egui and redraws when egui asks for it.
    pub fn on_event(&mut self, event: &WindowEvent) {
        if let WindowEvent::Resized(size) = event {
            self.gpu.resize(size.width, size.height);
        }
        if self.state.on_window_event(&self.window, event).repaint {
            self.window.request_redraw();
        }
    }

    /// Runs `ui` for one frame and draws the result. Returns how long until
    /// egui wants the next frame (`Duration::MAX` if not until input arrives).
    pub fn paint(&mut self, ui: impl FnMut(&mut egui::Ui)) -> Duration {
        let input = self.state.take_egui_input(&self.window);
        let mut output = self.ctx.run_ui(input, ui);
        self.state.handle_platform_output(&self.window, output.platform_output);
        let jobs = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        let screen = ScreenDescriptor {
            size_in_pixels: [self.gpu.config.width, self.gpu.config.height],
            pixels_per_point: output.pixels_per_point,
        };
        for (id, deltas) in &output.textures_delta.set {
            for delta in deltas {
                self.renderer.update_texture(&self.gpu.device, &self.gpu.queue, *id, delta);
            }
        }
        self.gpu.draw(&mut self.renderer, &jobs, &screen);
        for id in &output.textures_delta.free {
            self.renderer.free_texture(id);
        }
        // egui checks that every texture change was applied.
        output.textures_delta.clear();
        output.viewport_output.get(&ViewportId::ROOT).map_or(Duration::MAX, |v| v.repaint_delay)
    }
}

impl Gpu {
    fn new(window: Arc<Window>) -> Result<Gpu> {
        let crate::gpu::GpuTarget { surface, adapter } = crate::gpu::request_adapter(&window)?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).context("request device")?;
        let caps = surface.get_capabilities(&adapter);
        let format = egui_wgpu::preferred_framebuffer_format(&caps.formats).context("no usable surface format")?;
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);
        Ok(Gpu { surface, device, queue, config })
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.config.width = width.max(1);
        self.config.height = height.max(1);
        self.surface.configure(&self.device, &self.config);
    }

    fn draw(&self, renderer: &mut Renderer, jobs: &[egui::ClippedPrimitive], screen: &ScreenDescriptor) {
        let texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            other => {
                tracing::debug!(?other, "skipping UI frame");
                return;
            }
        };
        let view = texture.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let extra = renderer.update_buffers(&self.device, &self.queue, &mut encoder, jobs, screen);
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("egui"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        renderer.render(&mut pass.forget_lifetime(), jobs, screen);
        self.queue.submit(extra.into_iter().chain([encoder.finish()]));
        self.queue.present(texture);
    }
}
