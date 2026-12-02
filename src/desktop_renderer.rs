// SPDX-License-Identifier: GPL-3.0-only

use crate::{
    CAMERA_UNIFORM_FLOATS, adaptive_viewport,
    gpu_render::{GpuViewport, ViewportPass},
};

pub(super) struct Renderer {
    surface: wgpu::Surface<'static>,
    pub(super) config: wgpu::SurfaceConfiguration,
    pub(super) viewport: GpuViewport,
    pub(super) frame_submitted: bool,
    egui_renderer: egui_wgpu::Renderer,
}

impl Renderer {
    pub(super) async fn new(
        instance: wgpu::Instance,
        surface: wgpu::Surface<'static>,
        size: winit::dpi::PhysicalSize<u32>,
        stage: impl Fn(&'static str),
    ) -> Result<Self, String> {
        stage("Selecting a graphics adapter");
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .ok_or("No compatible GPU found")?;
        println!(
            "GPU: {} ({:?})",
            adapter.get_info().name,
            adapter.get_info().backend
        );
        stage("Preparing the graphics device");
        let required_features = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
        let (device, queue) = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    required_features,
                    ..Default::default()
                },
                None,
            )
            .await
            .map_err(|error| format!("GPU device: {error}"))?;
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("The GPU does not support the window surface")?;
        config.desired_maximum_frame_latency = 1;
        if surface
            .get_capabilities(&adapter)
            .usages
            .contains(wgpu::TextureUsages::COPY_SRC)
        {
            config.usage |= wgpu::TextureUsages::COPY_SRC;
        }
        stage("Configuring the display surface");
        surface.configure(&device, &config);
        let viewport = GpuViewport::new(
            device,
            queue,
            config.format,
            [config.width, config.height],
            &stage,
        );
        stage("Preparing interface controls");
        let egui_renderer =
            egui_wgpu::Renderer::new(&viewport.device, config.format, None, 1, false);
        Ok(Self {
            surface,
            config,
            viewport,
            frame_submitted: false,
            egui_renderer,
        })
    }

    pub(super) fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.viewport.device, &self.config);
        self.viewport.resize(width, height);
    }
    pub(super) fn render(
        &mut self,
        data: [f32; CAMERA_UNIFORM_FLOATS],
        progress: Option<u32>,
        advance: bool,
        refine_tiles: Option<std::ops::Range<u32>>,
        render_size: [u32; 2],
        gui: egui::FullOutput,
        ctx: &egui::Context,
        capture: bool,
        adaptive: bool,
        preview_work: Option<adaptive_viewport::PreviewWork>,
    ) -> Option<Result<image::RgbaImage, String>> {
        self.frame_submitted = false;
        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(&self.viewport.device, &self.config);
                return capture.then(|| Err("Surface unavailable; try saving again".into()));
            }
            Err(error) => {
                eprintln!("Surface: {error}");
                return capture.then(|| Err(format!("Surface: {error}")));
            }
        };
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self
            .viewport
            .device
            .create_command_encoder(&Default::default());
        let submission = self.viewport.encode(
            &mut encoder,
            &view,
            ViewportPass {
                uniforms: data,
                progress,
                advance,
                refine_tiles,
                render_size,
                capture,
                adaptive,
                preview_work,
            },
        );
        let row_size = self.config.width * 4;
        let padded_row = row_size.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let capture_buffer = if capture && self.config.usage.contains(wgpu::TextureUsages::COPY_SRC)
        {
            let buffer = self.viewport.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Preset thumbnail"),
                size: u64::from(padded_row) * u64::from(self.config.height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &frame.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_row),
                        rows_per_image: Some(self.config.height),
                    },
                },
                wgpu::Extent3d {
                    width: self.config.width,
                    height: self.config.height,
                    depth_or_array_layers: 1,
                },
            );
            Some(buffer)
        } else {
            None
        };
        let jobs = ctx.tessellate(gui.shapes, gui.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: gui.pixels_per_point,
        };
        for (id, delta) in &gui.textures_delta.set {
            self.egui_renderer.update_texture(
                &self.viewport.device,
                &self.viewport.queue,
                *id,
                delta,
            );
        }
        let buffers = self.egui_renderer.update_buffers(
            &self.viewport.device,
            &self.viewport.queue,
            &mut encoder,
            &jobs,
            &screen,
        );
        {
            let load = if submission.drew_viewport {
                wgpu::LoadOp::Load
            } else {
                wgpu::LoadOp::Clear(wgpu::Color::BLACK)
            };
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Interface"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            self.egui_renderer
                .render(&mut pass.forget_lifetime(), &jobs, &screen);
        }
        self.viewport
            .queue
            .submit(buffers.into_iter().chain(Some(encoder.finish())));
        let presentation = self.viewport.on_submitted(submission);
        self.frame_submitted = true;
        for id in &gui.textures_delta.free {
            self.egui_renderer.free_texture(id);
        }
        frame.present();
        self.viewport.on_presented(presentation);
        if !capture {
            return None;
        }
        let Some(buffer) = capture_buffer else {
            return Some(Err(
                "Screenshot is not supported by this graphics surface".into()
            ));
        };
        let slice = buffer.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        let _ = self.viewport.device.poll(wgpu::Maintain::Wait);
        if let Err(error) = receiver
            .recv()
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()))
        {
            return Some(Err(error));
        }
        let mapped = slice.get_mapped_range();
        let mut rgba = Vec::with_capacity((row_size * self.config.height) as usize);
        for row in mapped
            .chunks(padded_row as usize)
            .take(self.config.height as usize)
        {
            rgba.extend_from_slice(&row[..row_size as usize]);
        }
        drop(mapped);
        buffer.unmap();
        if matches!(
            self.config.format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            for pixel in rgba.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        } else if !matches!(
            self.config.format,
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb
        ) {
            return Some(Err(format!(
                "Unsupported screenshot format: {:?}",
                self.config.format
            )));
        }
        Some(
            image::RgbaImage::from_raw(self.config.width, self.config.height, rgba)
                .ok_or_else(|| "Invalid screenshot dimensions".to_string()),
        )
    }
}
