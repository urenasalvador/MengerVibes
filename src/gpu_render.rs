// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

pub(super) mod graph;
pub(super) mod progress;
pub(super) mod still;

use crate::{
    CAMERA_UNIFORM_BYTES, COMPOSITE_SHADER, FRACTAL_SHADER, REFINE_TILE_HEIGHT, REFINE_TILE_WIDTH,
    adaptive_viewport, graph_render, hdri, intelligent_sampling, noise_sampling,
    pixel_sampling, viewport_denoise,
};
use mengervibes::render_engine::camera::*;

pub(super) struct ViewportPass {
    pub uniforms: [f32; CAMERA_UNIFORM_FLOATS],
    pub progress: Option<u32>,
    pub advance: bool,
    pub refine_tiles: Option<std::ops::Range<u32>>,
    pub render_size: [u32; 2],
    pub capture: bool,
    pub adaptive: bool,
    pub preview_work: Option<adaptive_viewport::PreviewWork>,
}

pub(super) struct Submission {
    pub drew_viewport: bool,
    convergence: Option<wgpu::Buffer>,
    balance_buffer: Option<wgpu::Buffer>,
    wait_for_work: bool,
    preview_work: Option<adaptive_viewport::PreviewWork>,
    display_size: Option<Option<[f32; 2]>>,
    record_samples: Option<u32>,
}

pub(super) struct Presentation {
    balance_buffer: Option<wgpu::Buffer>,
    record_samples: Option<u32>,
}

pub(super) struct LastViewportComposite {
    bind: wgpu::BindGroup,
    uniforms: [f32; CAMERA_UNIFORM_FLOATS],
    region: [u32; 4],
}

pub(super) struct GpuViewport {
    pub(super) extent: [u32; 2],
    pub(super) format: wgpu::TextureFormat,
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    #[cfg(test)]
    pub(super) legacy_pipelines: Option<(wgpu::RenderPipeline, wgpu::RenderPipeline)>,
    pub(super) camera_buffer: wgpu::Buffer,
    pub(super) camera_bind: wgpu::BindGroup,
    pub(super) camera_layout: wgpu::BindGroupLayout,
    pub(super) blue_noise: wgpu::TextureView,
    pub(super) fallback_environment: hdri::Environment,
    pub(super) environment_view: Option<hdri::Environment>,
    pub(super) composite_pipeline: wgpu::RenderPipeline,
    pub(super) accumulation: wgpu::Texture,
    pub(super) composite_bind: wgpu::BindGroup,
    pub(super) preview: wgpu::Texture,
    pub(super) preview_bind: wgpu::BindGroup,
    pub(super) preview_dimensions: Option<[f32; 2]>,
    pub(super) last_viewport_composite: Option<LastViewportComposite>,
    pub(super) show_last_viewport_composite: bool,
    pub(super) hide_viewport: bool,
    pub(super) render_region: Option<[f32; 4]>,
    pub(super) white_balance_pixel: Option<[f32; 2]>,
    pub(super) white_balance_sample: Option<[f32; 3]>,
    pub(super) viewport_in_flight: Option<adaptive_viewport::InFlight>,
    pub(super) poll_redraw: bool,
    pub(super) viewport_timing: Option<adaptive_viewport::GpuTiming>,
    pub(super) noise_pipelines: Arc<std::sync::OnceLock<noise_sampling::Pipelines>>,
    pub(super) noise_compiling: [bool; 2],
    pub(super) noise_buffers: Option<noise_sampling::Buffers>,
    pub(super) noise_plan: Option<noise_sampling::Plan>,
    pub(super) noise_pending: Option<noise_sampling::Readback>,
    pub(super) noise_remaining: Option<u32>,
    pub(super) noise_tiles: Option<noise_sampling::ActiveTiles>,
    pub(super) viewport_denoise: viewport_denoise::ViewportDenoise,
    pub(super) intelligent_sampling: intelligent_sampling::IntelligentSampling,
    pub(super) graph: Option<graph_render::Prepared>,
    pub(super) legacy_source: Arc<str>,
}

impl GpuViewport {
    pub(super) fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        format: wgpu::TextureFormat,
        extent: [u32; 2],
        stage: impl Fn(&'static str),
    ) -> Self {
        stage("Preparing viewport resources");
        let camera_layout = hdri::layout(&device, false);
        let camera_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Camera"),
            size: CAMERA_UNIFORM_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let fallback_environment = hdri::from_rgb(1, 1, &[0.0; 3]);
        let blue_noise = pixel_sampling::blue_noise_view(&device, &queue);
        let camera_bind = hdri::bind(
            &device,
            &queue,
            &camera_layout,
            &camera_buffer,
            &fallback_environment,
            &blue_noise,
        );
        stage("Preparing the viewport display");
        let composite_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Progressive composite"),
            source: wgpu::ShaderSource::Wgsl(COMPOSITE_SHADER.into()),
        });
        let composite_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Progressive display"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &composite_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &composite_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let (accumulation, composite_bind) = Self::create_accumulation(
            &device,
            &composite_pipeline,
            &camera_buffer,
            extent[0],
            extent[1],
        );
        let (preview, preview_bind) = Self::create_accumulation(
            &device,
            &composite_pipeline,
            &camera_buffer,
            extent[0],
            extent[1],
        );
        let viewport_timing = device
            .features()
            .contains(wgpu::Features::TIMESTAMP_QUERY)
            .then(|| adaptive_viewport::GpuTiming::new(&device, &queue));
        Self {
            device,
            queue,
            extent,
            format,
            #[cfg(test)]
            legacy_pipelines: None,
            camera_buffer,
            camera_bind,
            camera_layout,
            blue_noise,
            fallback_environment,
            environment_view: None,
            composite_pipeline,
            accumulation,
            composite_bind,
            preview,
            preview_bind,
            preview_dimensions: None,
            last_viewport_composite: None,
            show_last_viewport_composite: false,
            hide_viewport: false,
            render_region: None,
            white_balance_pixel: None,
            white_balance_sample: None,
            viewport_denoise: Default::default(),
            intelligent_sampling: Default::default(),
            viewport_in_flight: None,
            poll_redraw: false,
            viewport_timing,
            noise_pipelines: Arc::default(),
            noise_compiling: [false; 2],
            noise_buffers: None,
            noise_plan: None,
            noise_pending: None,
            noise_remaining: None,
            noise_tiles: None,
            graph: None,
            legacy_source: FRACTAL_SHADER.into(),
        }
    }

    pub(super) fn create_viewport_pipelines(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        camera_layout: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
        mut pipeline_ready: impl FnMut(),
    ) -> (wgpu::RenderPipeline, wgpu::RenderPipeline) {
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Viewport camera and HDRI"),
            bind_group_layouts: &[camera_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Fractal pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        pipeline_ready();
        let progress_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Progressive fractal"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_progress"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba16Float,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::Constant,
                            dst_factor: wgpu::BlendFactor::OneMinusConstant,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent::REPLACE,
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        pipeline_ready();
        (pipeline, progress_pipeline)
    }

    fn active_source(&self) -> &Arc<str> {
        self.graph
            .as_ref()
            .map_or(&self.legacy_source, |graph| &graph.recipe.source)
    }

    #[cfg(test)]
    pub(super) fn prepare_legacy_viewport_for_tests(&mut self) {
        let shader = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("Built-in distance fields"),
                source: wgpu::ShaderSource::Wgsl(FRACTAL_SHADER.into()),
            });
        self.legacy_pipelines = Some(Self::create_viewport_pipelines(
            &self.device,
            &shader,
            &self.camera_layout,
            self.format,
            || {},
        ));
    }

    pub(super) fn viewport_pipelines(
        &self,
    ) -> Option<(wgpu::RenderPipeline, wgpu::RenderPipeline)> {
        if let Some(graph) = &self.graph {
            return Some((graph.main.clone(), graph.progressive.clone()));
        }
        #[cfg(test)]
        if let Some((main, progressive)) = &self.legacy_pipelines {
            return Some((main.clone(), progressive.clone()));
        }
        None
    }

    pub(super) fn pick_active_field(
        &self,
        uniforms: [f32; CAMERA_UNIFORM_FLOATS],
        uv: [f32; 2],
    ) -> Option<f32> {
        let graph = self.graph.as_ref()?;
        Self::pick_focus(
            &self.device,
            &self.queue,
            &self.camera_buffer,
            &graph.focus,
            &graph.focus_bind,
            uniforms,
            uv,
        )
    }

    pub(super) fn set_graph(&mut self, graph: Option<graph_render::Prepared>) {
        self.graph = graph;
        self.noise_pipelines = Arc::default();
        self.noise_compiling = [false; 2];
        self.noise_buffers = None;
        self.noise_pending = None;
        self.noise_plan = None;
        self.noise_remaining = None;
        self.noise_tiles = None;
        self.intelligent_sampling = Default::default();
        self.viewport_denoise.configure(None, true);
        self.viewport_denoise.pipeline = None;
        self.preview_dimensions = None;
    }

    pub(super) fn set_environment(&mut self, view: Option<&hdri::Environment>) {
        if self.environment_view.as_ref() == view {
            return;
        }
        self.environment_view = view.cloned();
        self.camera_bind = hdri::bind(
            &self.device,
            &self.queue,
            &self.camera_layout,
            &self.camera_buffer,
            view.unwrap_or(&self.fallback_environment),
            &self.blue_noise,
        );
    }

    pub(super) fn create_focus_pipeline(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        shader: &wgpu::ShaderModule,
        camera_buffer: &wgpu::Buffer,
        environment: &hdri::Environment,
        blue_noise: &wgpu::TextureView,
    ) -> (wgpu::RenderPipeline, wgpu::BindGroup) {
        let camera_layout = hdri::layout(device, false);
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Focus camera"),
            bind_group_layouts: &[&camera_layout],
            push_constant_ranges: &[],
        });
        let focus_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Pick focus distance"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_focus"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::R32Float.into())],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let focus_bind = hdri::bind(
            device,
            queue,
            &camera_layout,
            camera_buffer,
            environment,
            blue_noise,
        );
        (focus_pipeline, focus_bind)
    }

    pub(super) fn pick_focus(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        camera_buffer: &wgpu::Buffer,
        pipeline: &wgpu::RenderPipeline,
        bind: &wgpu::BindGroup,
        mut uniforms: [f32; CAMERA_UNIFORM_FLOATS],
        point: [f32; 2],
    ) -> Option<f32> {
        uniforms[36..38].copy_from_slice(&point);
        let bytes: Vec<_> = uniforms
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect();
        queue.write_buffer(camera_buffer, 0, &bytes);
        let size = wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Focus depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Focus depth readback"),
            size: 4,
            mapped_at_creation: false,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        });
        let view = texture.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Focus depth"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: Default::default(),
            },
            size,
        );
        let submission = queue.submit(Some(encoder.finish()));
        let slice = buffer.slice(..);
        let (send, receive) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
        let _ = device.poll(wgpu::Maintain::WaitForSubmissionIndex(submission));
        receive.try_recv().ok()?.ok()?;
        let mapped = slice.get_mapped_range();
        let depth = f32::from_ne_bytes(mapped[..4].try_into().ok()?);
        (depth.is_finite() && depth > 0.0).then(|| depth.clamp(0.0001, 30.0))
    }

    pub(super) fn create_accumulation(
        device: &wgpu::Device,
        pipeline: &wgpu::RenderPipeline,
        camera: &wgpu::Buffer,
        width: u32,
        height: u32,
    ) -> (wgpu::Texture, wgpu::BindGroup) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Accumulated samples"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let bind = Self::bind_composite(device, pipeline, camera, &texture);
        (texture, bind)
    }

    pub(super) fn bind_composite(
        device: &wgpu::Device,
        pipeline: &wgpu::RenderPipeline,
        camera: &wgpu::Buffer,
        texture: &wgpu::Texture,
    ) -> wgpu::BindGroup {
        let view = texture.create_view(&Default::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Accumulated samples"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: camera.as_entire_binding(),
                },
            ],
        })
    }

    pub(super) fn resize(&mut self, width: u32, height: u32) {
        self.extent = [width, height];
        (self.accumulation, self.composite_bind) = Self::create_accumulation(
            &self.device,
            &self.composite_pipeline,
            &self.camera_buffer,
            width,
            height,
        );
        (self.preview, self.preview_bind) = Self::create_accumulation(
            &self.device,
            &self.composite_pipeline,
            &self.camera_buffer,
            width,
            height,
        );
        self.preview_dimensions = None;
        self.last_viewport_composite = None;
        self.viewport_denoise.resize();
        self.intelligent_sampling.invalidate_view();
        self.noise_buffers = None;
        self.noise_pending = None;
        self.noise_remaining = None;
        self.noise_tiles = None;
    }

    pub(super) fn poll_viewport_denoise(&mut self) {
        self.viewport_denoise.poll(
            &self.device,
            &self.queue,
            &self.composite_pipeline,
            &self.camera_buffer,
            self.accumulation.size(),
        );
    }

    pub(super) fn prepare_intelligent_sampling(
        &mut self,
        denoise: bool,
        wake: impl FnOnce() + Send + 'static,
    ) -> bool {
        let source = self.active_source().clone();
        self.intelligent_sampling.request(
            &self.device,
            &self.camera_layout,
            &self.camera_buffer,
            &self.accumulation,
            denoise,
            source,
            wake,
        )
    }

    pub(super) fn prepare_noise_sampling(
        &mut self,
        denoise: bool,
        wake: impl FnOnce() + Send + 'static,
    ) -> bool {
        if self
            .noise_pipelines
            .get()
            .is_some_and(|pipelines| pipelines.ready(denoise))
        {
            return true;
        }
        let source = self.active_source().clone();
        let requested = &mut self.noise_compiling[usize::from(denoise)];
        if !*requested {
            *requested = true;
            let pipelines = self.noise_pipelines.clone();
            let device = self.device.clone();
            let camera = self.camera_layout.clone();
            std::thread::spawn(move || {
                pipelines
                    .get_or_init(|| noise_sampling::Pipelines::with_source(&device, false, source))
                    .sample_pipeline(&device, &camera, denoise);
                wake();
            });
        }
        false
    }

    pub(super) fn poll_noise_sampling(&mut self) {
        if let Some(pending) = &self.noise_pending {
            let _ = self.device.poll(wgpu::Maintain::Poll);
            if let Some(result) = pending.poll() {
                self.noise_pending = None;
                if let Some((remaining, tiles)) = result {
                    self.noise_remaining = Some(remaining);
                    self.noise_tiles = Some(tiles);
                }
            }
        }
    }

    pub(super) fn poll_viewport_work(&mut self) -> Option<Option<adaptive_viewport::PassStats>> {
        let pending = self.viewport_in_flight.as_ref()?;
        let _ = self.device.poll(wgpu::Maintain::Poll);
        let result = pending.poll(self.viewport_timing.as_ref())?;
        self.viewport_in_flight = None;
        Some(result)
    }

    pub(super) fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        input: ViewportPass,
    ) -> Submission {
        let ViewportPass {
            uniforms: mut data,
            progress,
            advance,
            refine_tiles,
            render_size,
            capture,
            adaptive,
            preview_work,
        } = input;
        let full_size = self.extent;
        let needs_composite = data[SCENE_OPTIONS_UNIFORM + 2] >= 2.0
            || data[SCENE_COLOR_UNIFORM..GRAPH_PARAMETER_OFFSET]
                .iter()
                .any(|&channel| channel != 0.0)
            || self.white_balance_pixel.is_some();
        let preview_size = (render_size != full_size || preview_work.is_some() || needs_composite)
            .then(|| render_size.map(|side| side as f32));
        if let Some([width, height]) = preview_size {
            // A preview with adaptive work keeps the normal filter of the full viewport. It no longer
            // sets FULL_PRECISION_PREVIEW_UNIFORM: that flag gave moving frames the 3072-step budget
            // and the stricter shadows, cost 20-50% more with Mandelbulb or Amazing Surface and
            // changed under 1.2% of the pixels (benchmark_gpu_preview_flag_image, 2026-12-01).
            if preview_work.is_none() {
                data[10] *= height / full_size[1] as f32;
            }
            data[53] = width;
        }
        let [region_x, region_y, region_width, region_height] =
            region_pixels(self.render_region, render_size);
        let [columns, rows] = noise_sampling::viewport_tile_grid([region_width, region_height]);
        let active_tiles = self
            .noise_tiles
            .as_ref()
            .filter(|_| self.noise_plan.is_some());
        let tile_count = active_tiles.map_or(columns * rows, noise_sampling::ActiveTiles::len);
        let sample_incomplete = refine_tiles
            .as_ref()
            .is_some_and(|tiles| tiles.end < tile_count);
        let false_color = data[SCENE_OPTIONS_UNIFORM + 2] == 2.0;
        let publish_false_color_pass =
            false_color && progress.is_some() && advance && !sample_incomplete;
        let needs_cached_preview = (progress == Some(0) || false_color && progress.is_some())
            && (!advance || sample_incomplete);
        let cached_preview = needs_cached_preview
            .then_some(self.preview_dimensions)
            .flatten();
        // Composite dimensions are separate from the tracing controls. This
        // keeps the cached preview available while the first sample renders.
        let display_size = cached_preview.or(preview_size).unwrap_or([0.0; 2]);
        data[54] = preview_size.map_or(0.0, |size| size[1]);
        data[55] = display_size[0];
        data[83] = display_size[1];
        data[NOISE_SAMPLING_UNIFORM] = full_size[0] as f32;
        let frozen = self
            .last_viewport_composite
            .as_ref()
            .filter(|_| self.show_last_viewport_composite);
        let viewport_pipelines = (!self.hide_viewport || capture)
            .then(|| self.viewport_pipelines())
            .flatten();
        let draw_scene = viewport_pipelines.is_some();
        let has_viewport_pass = draw_scene || frozen.is_some();
        if has_viewport_pass {
            let display_uniforms = frozen.map_or(&data, |image| &image.uniforms);
            let bytes: Vec<u8> = display_uniforms
                .iter()
                .flat_map(|v| v.to_ne_bytes())
                .collect();
            self.queue.write_buffer(&self.camera_buffer, 0, &bytes);
        }
        let timing = self
            .viewport_timing
            .as_ref()
            .filter(|_| draw_scene && preview_work.is_some());
        let mut convergence = None;
        if let Some((_, progressive)) = &viewport_pipelines
            && (advance || (progress.is_none() && preview_size.is_some()))
        {
            let index = progress.unwrap_or(0);
            let first_tile = refine_tiles.as_ref().is_none_or(|tiles| tiles.start == 0);
            let target = if progress.is_some() {
                &self.accumulation
            } else {
                &self.preview
            };
            let accumulation_view = target.create_view(&Default::default());
            let source = self.active_source().clone();
            let denoise_guides = advance
                && self.viewport_denoise.prepare(
                    &self.device,
                    &self.camera_layout,
                    target.size(),
                    &source,
                );
            let noise = self
                .noise_plan
                .filter(|_| advance)
                .zip(self.noise_pipelines.get())
                .map(|(plan, pipelines)| {
                    let buffers = self.noise_buffers.get_or_insert_with(|| {
                        noise_sampling::Buffers::new(&self.device, pipelines, target)
                    });
                    if index == 0 && first_tile {
                        buffers.reset(encoder);
                    }
                    (plan, pipelines, buffers)
                });
            let guided_sampling = advance && self.intelligent_sampling.enabled;
            let ray_guides = self
                .intelligent_sampling
                .resources()
                .filter(|_| guided_sampling && index != 1);
            let guide_views = self
                .viewport_denoise
                .guides
                .as_ref()
                .filter(|_| denoise_guides)
                .map(|guides| {
                    guides
                        .each_ref()
                        .map(|texture| texture.create_view(&Default::default()))
                });
            let load = if index == 0 && first_tile {
                wgpu::LoadOp::Clear(wgpu::Color::BLACK)
            } else {
                wgpu::LoadOp::Load
            };
            let attachment = |view| {
                Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })
            };
            let mut attachments = vec![attachment(&accumulation_view)];
            if let Some((_, _, buffers)) = &noise {
                attachments.push(attachment(&buffers.half_view));
            }
            if let Some(guides) = ray_guides.filter(|_| index == 0) {
                attachments.push(attachment(guides.geometry()));
            }
            if let Some(views) = &guide_views {
                attachments.extend(views.iter().map(attachment));
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Render viewport sample"),
                color_attachments: &attachments,
                depth_stencil_attachment: None,
                timestamp_writes: timing.map(adaptive_viewport::GpuTiming::writes),
                occlusion_query_set: None,
            });
            if let Some((_, pipelines, buffers)) = &noise {
                pass.set_pipeline(pipelines.sample_pipeline(
                    &self.device,
                    &self.camera_layout,
                    denoise_guides,
                ));
                pass.set_bind_group(1, &buffers.mask_bind, &[]);
            } else if let Some(guides) = ray_guides {
                guides.bind(&mut pass, index == 0, denoise_guides);
            } else {
                let pipeline = self
                    .viewport_denoise
                    .pipeline
                    .as_ref()
                    .filter(|_| denoise_guides)
                    .unwrap_or(progressive);
                pass.set_pipeline(pipeline);
            }
            pass.set_bind_group(0, &self.camera_bind, &[]);
            let weight = 1.0 / (index + 1) as f64;
            pass.set_blend_constant(wgpu::Color {
                r: weight,
                g: weight,
                b: weight,
                a: 1.0,
            });
            // The still preview starts with a fresh sample after interaction.
            if let Some([width, height]) = preview_size {
                pass.set_viewport(0.0, 0.0, width, height, 0.0, 1.0);
            }
            if let Some(tiles) = refine_tiles
                .or_else(|| active_tiles.filter(|_| advance).map(|tiles| 0..tiles.len()))
            {
                for index in tiles {
                    let tile = active_tiles.map_or(index, |tiles| tiles.tile(index));
                    let x = (tile % columns) * REFINE_TILE_WIDTH;
                    let y = (tile / columns) * REFINE_TILE_HEIGHT;
                    pass.set_scissor_rect(
                        region_x + x,
                        region_y + y,
                        REFINE_TILE_WIDTH.min(region_width - x),
                        REFINE_TILE_HEIGHT.min(region_height - y),
                    );
                    pass.draw(0..3, 0..1);
                }
            } else {
                pass.set_scissor_rect(region_x, region_y, region_width, region_height);
                pass.draw(0..3, 0..1);
            }
            drop(pass);
            if let Some((plan, pipelines, buffers)) = noise {
                if !sample_incomplete && index + 1 == plan.next_check(index) {
                    convergence = Some(buffers.check(
                        &self.device,
                        &self.queue,
                        encoder,
                        pipelines,
                        render_size,
                        plan,
                        index + 1,
                    ));
                }
            }
            if guided_sampling && !sample_incomplete {
                if let Some(guides) = ray_guides.filter(|_| index == 0) {
                    guides.save_first_sample(encoder, target, render_size);
                } else if index == 1 {
                    if let Some(guides) = self.intelligent_sampling.resources() {
                        guides.allocate(encoder, render_size);
                    }
                }
            }
        }
        // False Color emphasizes small changes across tile boundaries. Present a complete pass.
        if draw_scene && publish_false_color_pass {
            encoder.copy_texture_to_texture(
                self.accumulation.as_image_copy(),
                self.preview.as_image_copy(),
                wgpu::Extent3d {
                    width: render_size[0],
                    height: render_size[1],
                    depth_or_array_layers: 1,
                },
            );
        }
        if let Some(timing) = timing {
            timing.resolve(encoder, &self.device, &self.preview, &self.camera_buffer);
        }
        if has_viewport_pass {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Fractal"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some((main, _)) = viewport_pipelines {
                let [x, y, width, height] = region_pixels(self.render_region, full_size);
                pass.set_scissor_rect(x, y, width, height);
                if progress.is_some() || preview_size.is_some() {
                    pass.set_pipeline(&self.composite_pipeline);
                    let bind = if false_color && progress.is_some() {
                        self.viewport_denoise
                            .display
                            .as_ref()
                            .unwrap_or(&self.preview_bind)
                    } else if cached_preview.is_some() || progress.is_none() {
                        &self.preview_bind
                    } else {
                        self.viewport_denoise
                            .display
                            .as_ref()
                            .unwrap_or(&self.composite_bind)
                    };
                    pass.set_bind_group(0, bind, &[]);
                    self.last_viewport_composite = Some(LastViewportComposite {
                        bind: bind.clone(),
                        uniforms: data,
                        region: [x, y, width, height],
                    });
                } else {
                    pass.set_pipeline(&main);
                    pass.set_bind_group(0, &self.camera_bind, &[]);
                }
                pass.draw(0..3, 0..1);
            } else if let Some(image) = frozen {
                let [x, y, width, height] = image.region;
                pass.set_scissor_rect(x, y, width, height);
                pass.set_pipeline(&self.composite_pipeline);
                pass.set_bind_group(0, &image.bind, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        let balance_buffer = self
            .white_balance_pixel
            .take()
            .filter(|_| draw_scene && progress.is_none())
            .map(|point| {
                let [x, y] = std::array::from_fn(|axis| {
                    ((point[axis] * render_size[axis] as f32) as u32).min(render_size[axis] - 1)
                });
                let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("White balance sample"),
                    size: 8,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo {
                        texture: &self.preview,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x, y, z: 0 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyBufferInfo {
                        buffer: &buffer,
                        layout: wgpu::TexelCopyBufferLayout::default(),
                    },
                    wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                );
                buffer
            });
        let record_samples = progress
            .filter(|_| cached_preview.is_none() && self.viewport_denoise.display.is_some())
            .map(|samples| samples + u32::from(advance && !sample_incomplete));
        Submission {
            drew_viewport: has_viewport_pass,
            convergence,
            balance_buffer,
            wait_for_work: adaptive
                && draw_scene
                && (advance || preview_size.is_some() && progress.is_none()),
            preview_work,
            display_size: (draw_scene && (progress.is_none() || publish_false_color_pass))
                .then_some(preview_size),
            record_samples,
        }
    }

    pub(super) fn on_submitted(&mut self, submission: Submission) -> Presentation {
        let Submission {
            convergence,
            balance_buffer,
            wait_for_work,
            preview_work,
            display_size,
            record_samples,
            ..
        } = submission;
        if let Some(buffer) = convergence {
            self.noise_pending = Some(noise_sampling::Readback::new(buffer));
        }
        if wait_for_work {
            let timing = self
                .viewport_timing
                .as_ref()
                .filter(|_| preview_work.is_some());
            self.viewport_in_flight = Some(adaptive_viewport::InFlight::submit(
                &self.queue,
                timing,
                preview_work,
            ));
        }
        if let Some(size) = display_size {
            self.preview_dimensions = size;
        }
        Presentation {
            balance_buffer,
            record_samples,
        }
    }

    pub(super) fn on_presented(&mut self, presentation: Presentation) {
        if let Some(buffer) = presentation.balance_buffer {
            let slice = buffer.slice(..);
            let (send, response) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |result| {
                let _ = send.send(result);
            });
            let _ = self.device.poll(wgpu::Maintain::Wait);
            if matches!(response.recv(), Ok(Ok(()))) {
                let bytes = slice.get_mapped_range();
                self.white_balance_sample = Some(std::array::from_fn(|channel| {
                    let offset = channel * 2;
                    half::f16::from_le_bytes([bytes[offset], bytes[offset + 1]]).to_f32()
                }));
            }
        }
        if let Some(samples) = presentation.record_samples {
            self.viewport_denoise.record_presentation(samples);
        }
    }
}

pub(super) fn region_pixels(region: Option<[f32; 4]>, [width, height]: [u32; 2]) -> [u32; 4] {
    let Some([left, top, right, bottom]) = region else {
        return [0, 0, width, height];
    };
    let axis = |start: f32, end: f32, size: u32| {
        let start = ((start.clamp(0.0, 1.0) * size as f32).floor() as u32).min(size - 1);
        let end = ((end.clamp(0.0, 1.0) * size as f32).ceil() as u32)
            .max(start + 1)
            .min(size);
        (start, end - start)
    };
    let (x, width) = axis(left, right, width);
    let (y, height) = axis(top, bottom, height);
    [x, y, width, height]
}

#[test]
fn renders_a_progressive_pass_to_an_offscreen_texture() {
    let instance = wgpu::Instance::default();
    let Some(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
        eprintln!("No GPU adapter; skipping offscreen viewport test");
        return;
    };
    let (device, queue) =
        pollster::block_on(adapter.request_device(&Default::default(), None)).unwrap();
    let size = [64, 64];
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut viewport = GpuViewport::new(device.clone(), queue.clone(), format, size, |_| {});
    viewport.prepare_legacy_viewport_for_tests();
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Offscreen viewport test"),
        size: wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 64 * 64 * 4,
        mapped_at_creation: false,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
    });
    let app = crate::App::default();
    let pass = || ViewportPass {
        uniforms: app.camera_uniforms([64.0; 2], Some(0), [0.0; 4], false),
        progress: Some(0),
        advance: true,
        refine_tiles: None,
        render_size: size,
        capture: false,
        adaptive: false,
        preview_work: None,
    };
    let mut commands = device.create_command_encoder(&Default::default());
    let submission = viewport.encode(&mut commands, &view, pass());
    assert!(submission.drew_viewport);
    commands.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: None,
            },
        },
        target.size(),
    );
    queue.submit(Some(commands.finish()));
    let presentation = viewport.on_submitted(submission);
    viewport.on_presented(presentation);
    let (sender, receiver) = std::sync::mpsc::channel();
    readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
    let _ = device.poll(wgpu::Maintain::Wait);
    receiver.recv().unwrap().unwrap();
    let pixels = readback.slice(..).get_mapped_range();
    assert!(pixels.chunks_exact(4).any(|pixel| pixel != &pixels[..4]));

    viewport.hide_viewport = true;
    let mut commands = device.create_command_encoder(&Default::default());
    assert!(!viewport.encode(&mut commands, &view, pass()).drew_viewport);
}
