// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use mengervibes::{
    math_graph::{Id, Project},
    render_engine::{self, StillRenderer},
};

use crate::{denoise, noise_sampling};

const TILE_SIZE: u32 = 128;
const MAX_SAMPLE_BATCH: u32 = 8;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone)]
pub(crate) struct Request {
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub noise: noise_sampling::Settings,
    pub time_limit: Duration,
    pub denoise: Option<denoise::Backend>,
    pub uniforms: [f32; crate::CAMERA_UNIFORM_FLOATS],
    pub environment: Option<crate::hdri::Environment>,
}

impl Request {
    pub fn shared(&self) -> render_engine::Request {
        render_engine::Request {
            width: self.width,
            height: self.height,
            samples: self.samples,
            time_limit: self.time_limit,
            uniforms: self.uniforms,
            environment: self.environment.as_ref().map(crate::hdri::Environment::cpu),
        }
    }
}

// The GPU cannot be interrupted mid-submission. Small submissions bound the
// amount of work already queued, while this detects sustained slowdowns.
#[derive(Default)]
pub(crate) struct RenderWatchdog {
    slow_batches: u32,
}
impl RenderWatchdog {
    pub(crate) fn observe(&mut self, elapsed: Duration) -> Result<(), String> {
        if elapsed >= Duration::from_millis(1000) {
            return Err("Render stopped: GPU work took too long. Lower Detail quality in Surface and try again.".into());
        }
        if elapsed >= Duration::from_millis(400) {
            self.slow_batches += 1;
        } else {
            self.slow_batches = 0;
        }
        if self.slow_batches >= 2 {
            return Err("Render stopped: GPU is responding slowly. Lower Detail quality in Surface and try again.".into());
        }
        Ok(())
    }
}

pub(crate) struct Pipelines {
    samples: wgpu::RenderPipeline,
    denoise_samples: OnceLock<wgpu::RenderPipeline>,
    composite: wgpu::RenderPipeline,
    camera_layout: wgpu::BindGroupLayout,
    blue_noise: wgpu::TextureView,
    noise: OnceLock<noise_sampling::Pipelines>,
    source: Arc<str>,
}

impl Pipelines {
    #[cfg(test)]
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self::with_source(device, queue, crate::FRACTAL_SHADER.into())
    }

    #[cfg(test)]
    pub(crate) fn with_source(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: Arc<str>,
    ) -> Self {
        Self::with_progress(device, queue, source, |_| {})
    }

    pub(crate) fn with_progress(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: Arc<str>,
        mut progress: impl FnMut(f32),
    ) -> Self {
        let camera_layout = crate::hdri::layout(device, true);
        let samples =
            sample_pipeline_with_source(device, &camera_layout, "fs_export", false, &source);
        progress(0.5);
        let shader_display = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Export display"),
            source: wgpu::ShaderSource::Wgsl(crate::COMPOSITE_SHADER.into()),
        });
        let composite = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Export output"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader_display,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader_display,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba8UnormSrgb.into())],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let blue_noise = crate::pixel_sampling::blue_noise_view(device, queue);
        progress(1.0);
        Self {
            samples,
            denoise_samples: OnceLock::new(),
            composite,
            camera_layout,
            blue_noise,
            noise: OnceLock::new(),
            source,
        }
    }
}

#[cfg(test)]
pub(crate) fn sample_pipeline(
    device: &wgpu::Device,
    camera_layout: &wgpu::BindGroupLayout,
    entry: &'static str,
    denoise: bool,
) -> wgpu::RenderPipeline {
    sample_pipeline_with_source(device, camera_layout, entry, denoise, crate::FRACTAL_SHADER)
}

pub(crate) fn sample_pipeline_with_source(
    device: &wgpu::Device,
    camera_layout: &wgpu::BindGroupLayout,
    entry: &'static str,
    denoise: bool,
    source: &str,
) -> wgpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("Export sample layout"),
        bind_group_layouts: &[camera_layout],
        push_constant_ranges: &[],
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("Export fractal"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let target = Some(wgpu::ColorTargetState {
        format: wgpu::TextureFormat::Rgba16Float,
        blend: Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Constant,
                dst_factor: wgpu::BlendFactor::OneMinusConstant,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Constant,
                dst_factor: wgpu::BlendFactor::OneMinusConstant,
                operation: wgpu::BlendOperation::Add,
            },
        }),
        write_mask: wgpu::ColorWrites::ALL,
    });
    let targets = vec![target; if denoise { 3 } else { 1 }];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Export samples"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &targets,
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview: None,
        cache: None,
    })
}

pub(crate) enum Captured {
    Png(image::RgbaImage),
    Hdr(denoise::Frame),
}

pub(crate) fn render_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipelines: &Pipelines,
    request: &Request,
    cancel: &AtomicBool,
    tile: u32,
    progress: impl FnMut(f32),
) -> Result<image::RgbaImage, String> {
    let transparent = request.uniforms[crate::SCENE_OPTIONS_UNIFORM + 1] > 0.5;
    let runtime = request
        .denoise
        .filter(|_| !transparent)
        .map(denoise::Runtime::load)
        .transpose()?;
    match capture_pixels(device, queue, pipelines, request, cancel, tile, progress)? {
        Captured::Png(image) => Ok(image),
        Captured::Hdr(frame) => frame.finish(
            runtime.as_ref().expect("HDR capture uses OIDN"),
            request.uniforms[51],
            &request.uniforms,
            cancel,
        ),
    }
}

pub(crate) fn capture_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipelines: &Pipelines,
    request: &Request,
    cancel: &AtomicBool,
    tile: u32,
    mut progress: impl FnMut(f32),
) -> Result<Captured, String> {
    if request.width < 64
        || request.height < 64
        || request.width > 8192
        || request.height > 8192
        || request.samples == 0
    {
        return Err("Resolution must be 64-8192 pixels and samples must be positive".into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Render cancelled".into());
    }

    let alignment = device.limits().min_uniform_buffer_offset_alignment;
    let stride = (crate::CAMERA_UNIFORM_BYTES as u32).div_ceil(alignment) * alignment;
    let mut batch_bytes = vec![0; (stride * MAX_SAMPLE_BATCH) as usize];
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Export settings"),
        size: batch_bytes.len() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let environment = request
        .environment
        .clone()
        .unwrap_or_else(|| crate::hdri::from_rgb(1, 1, &[0.0; 3]));
    let camera_bind = crate::hdri::bind(
        device,
        queue,
        &pipelines.camera_layout,
        &uniform,
        &environment,
        &pipelines.blue_noise,
    );
    let tile_width = tile.min(request.width);
    let tile_height = tile.min(request.height);
    let (accum, composite_bind) = crate::GpuViewport::create_accumulation(
        device,
        &pipelines.composite,
        &uniform,
        tile_width,
        tile_height,
    );
    let accum_view = accum.create_view(&Default::default());
    let transparent = request.uniforms[crate::SCENE_OPTIONS_UNIFORM + 1] > 0.5;
    let denoise = request.denoise.is_some() && !transparent;
    let guides = denoise.then(|| denoise::guide_textures(device, accum.size()));
    let guide_views = guides.as_ref().map(|textures| {
        textures
            .each_ref()
            .map(|texture| texture.create_view(&Default::default()))
    });
    let mut attachments = vec![&accum_view];
    if let Some(views) = &guide_views {
        attachments.extend(views);
    }
    let noise = (!transparent)
        .then(|| request.noise.plan(request.samples))
        .flatten()
        .map(|plan| {
            let noise_pipelines = pipelines.noise.get_or_init(|| {
                noise_sampling::Pipelines::with_source(device, true, pipelines.source.clone())
            });
            let buffers = noise_sampling::Buffers::new(device, noise_pipelines, &accum);
            let samples =
                noise_pipelines.sample_pipeline(device, &pipelines.camera_layout, denoise);
            (plan, noise_pipelines, buffers, samples)
        });
    let pipeline = match &noise {
        Some((_, _, _, samples)) => samples,
        None if denoise => pipelines.denoise_samples.get_or_init(|| {
            sample_pipeline_with_source(
                device,
                &pipelines.camera_layout,
                "fs_export_denoise",
                true,
                &pipelines.source,
            )
        }),
        None => &pipelines.samples,
    };
    let mut sample_attachments = attachments.clone();
    if let Some((_, _, buffers, _)) = &noise {
        sample_attachments.insert(1, &buffers.half_view);
    }
    let out = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Export tile"),
        size: wgpu::Extent3d {
            width: tile_width,
            height: tile_height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let out_view = out.create_view(&Default::default());
    let pixel_size = if denoise { 8 } else { 4 };
    let row = (tile_width * pixel_size).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let plane_stride = u64::from(row) * u64::from(tile_height);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Export readback"),
        size: plane_stride * attachments.len() as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut hdr_frame = denoise
        .then(|| denoise::Frame::new(request.width, request.height))
        .transpose()?;
    let mut final_pixels = if denoise {
        Vec::new()
    } else {
        vec![0u8; request.width as usize * request.height as usize * 4]
    };
    let tiles_x = request.width.div_ceil(tile);
    let tiles_y = request.height.div_ceil(tile);
    let tile_count = tiles_x * tiles_y;
    let total = u64::from(tile_count) * u64::from(request.samples);
    let deadline = (!request.time_limit.is_zero()).then(|| Instant::now() + request.time_limit);
    let mut completed = 0u64;
    let mut last_progress = Instant::now();
    let mut watchdog = RenderWatchdog::default();
    let mut values = request.uniforms;
    values[3] = request.width as f32 / request.height as f32;
    values[10] = request.height as f32;
    values[11] = 0.0;
    values[crate::NOISE_SAMPLING_UNIFORM] = tile_width as f32;
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let x = tx * tile;
            let y = ty * tile;
            let width = tile.min(request.width - x);
            let height = tile.min(request.height - y);
            let remaining_pixels = request.width * (request.height - y) - x * height;
            let tile_deadline = deadline.map(|end| {
                let now = Instant::now();
                now + end
                    .saturating_duration_since(now)
                    .mul_f64(f64::from(width * height) / f64::from(remaining_pixels))
            });
            values[36..40].copy_from_slice(&[
                x as f32,
                y as f32,
                request.width as f32,
                request.height as f32,
            ]);
            let copy_tile = |encoder: &mut wgpu::CommandEncoder| {
                if guides.is_none() {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("Export conversion"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &out_view,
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
                    pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
                    pass.set_pipeline(&pipelines.composite);
                    pass.set_bind_group(0, &composite_bind, &[]);
                    pass.draw(0..3, 0..1);
                }
                let textures: &[&wgpu::Texture] = match &guides {
                    Some([albedo, normal]) => &[&accum, albedo, normal],
                    None => &[&out],
                };
                for (plane, texture) in textures.iter().enumerate() {
                    encoder.copy_texture_to_buffer(
                        texture.as_image_copy(),
                        wgpu::TexelCopyBufferInfo {
                            buffer: &buffer,
                            layout: wgpu::TexelCopyBufferLayout {
                                offset: plane as u64 * plane_stride,
                                bytes_per_row: Some(row),
                                rows_per_image: Some(height),
                            },
                        },
                        wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                    );
                }
            };
            let mut readback = None;
            let mut sample = 0;
            // Probe each tile with one sample before batching. Cost can vary sharply
            // across the image, even when tiles have the same dimensions.
            let mut batch_limit = 1;
            while sample < request.samples {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Render cancelled".into());
                }
                if sample > 0 && tile_deadline.is_some_and(|end| Instant::now() >= end) {
                    break;
                }
                let next_check = noise
                    .as_ref()
                    .map_or(request.samples, |(plan, _, _, _)| plan.next_check(sample));
                let batch = batch_limit
                    .min(request.samples - sample)
                    .min(next_check - sample);
                let final_batch = sample + batch == request.samples;
                let mut encoder = device.create_command_encoder(&Default::default());
                if sample == 0 {
                    if let Some((_, _, buffers, _)) = &noise {
                        buffers.reset(&mut encoder);
                    }
                }
                for slot in 0..batch {
                    let index = sample + slot;
                    values[22] = index as f32;
                    let offset = (stride * slot) as usize;
                    for (bytes, value) in batch_bytes[offset..]
                        [..crate::CAMERA_UNIFORM_BYTES as usize]
                        .chunks_exact_mut(4)
                        .zip(values)
                    {
                        bytes.copy_from_slice(&value.to_ne_bytes());
                    }
                    let color_attachments: Vec<_> = sample_attachments
                        .iter()
                        .map(|view| {
                            Some(wgpu::RenderPassColorAttachment {
                                view,
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    load: if index == 0 {
                                        wgpu::LoadOp::Clear(wgpu::Color::BLACK)
                                    } else {
                                        wgpu::LoadOp::Load
                                    },
                                    store: wgpu::StoreOp::Store,
                                },
                            })
                        })
                        .collect();
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("Export sample"),
                        color_attachments: &color_attachments,
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                    });
                    pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, &camera_bind, &[stride * slot]);
                    if let Some((_, _, buffers, _)) = &noise {
                        pass.set_bind_group(1, &buffers.mask_bind, &[]);
                    }
                    let weight = 1.0 / (index + 1) as f64;
                    pass.set_blend_constant(wgpu::Color {
                        r: weight,
                        g: weight,
                        b: weight,
                        a: if transparent { weight } else { 1.0 },
                    });
                    pass.draw(0..3, 0..1);
                }
                let convergence = noise
                    .as_ref()
                    .filter(|_| sample + batch == next_check && next_check < request.samples)
                    .map(|(plan, pipelines, buffers, _)| {
                        buffers.check(
                            device,
                            queue,
                            &mut encoder,
                            pipelines,
                            [width, height],
                            *plan,
                            sample + batch,
                        )
                    });
                if final_batch {
                    copy_tile(&mut encoder);
                }
                queue.write_buffer(&uniform, 0, &batch_bytes[..(stride * batch) as usize]);
                let started = Instant::now();
                let submission = queue.submit(Some(encoder.finish()));
                let convergence = convergence.map(noise_sampling::Readback::new);
                if final_batch {
                    readback = Some(map_tile(&buffer));
                }
                let _ = device.poll(wgpu::Maintain::WaitForSubmissionIndex(submission));
                let elapsed = started.elapsed();
                watchdog.observe(elapsed)?;
                batch_limit = if elapsed < Duration::from_millis(20) {
                    (batch_limit * 2).min(MAX_SAMPLE_BATCH)
                } else if elapsed > Duration::from_millis(60) {
                    (batch_limit / 2).max(1)
                } else {
                    batch_limit
                };
                if let Some(end) = tile_deadline {
                    let affordable = end.saturating_duration_since(Instant::now()).as_secs_f64()
                        / (elapsed.as_secs_f64().max(0.000_001) / f64::from(batch));
                    batch_limit = batch_limit.min((affordable as u32).max(1));
                }
                sample += batch;
                if completed + u64::from(sample) < total
                    && last_progress.elapsed() >= PROGRESS_INTERVAL
                {
                    progress((completed + u64::from(sample)) as f32 / total as f32);
                    last_progress = Instant::now();
                }
                if let Some(check) = convergence {
                    if check.wait()? == 0 {
                        break;
                    }
                }
            }
            let readback = readback.unwrap_or_else(|| {
                let mut encoder = device.create_command_encoder(&Default::default());
                copy_tile(&mut encoder);
                let submission = queue.submit(Some(encoder.finish()));
                let readback = map_tile(&buffer);
                let _ = device.poll(wgpu::Maintain::WaitForSubmissionIndex(submission));
                readback
            });
            readback
                .recv()
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            let mapped = buffer.slice(..).get_mapped_range();
            if let Some(frame) = &mut hdr_frame {
                frame.write_tile(
                    &mapped,
                    plane_stride as usize,
                    row as usize,
                    [x, y],
                    [width, height],
                );
            } else {
                for local_y in 0..height as usize {
                    let dest = ((y as usize + local_y) * request.width as usize + x as usize) * 4;
                    let source = local_y * row as usize;
                    let bytes = width as usize * 4;
                    final_pixels[dest..dest + bytes]
                        .copy_from_slice(&mapped[source..source + bytes]);
                }
            }
            drop(mapped);
            buffer.unmap();
            completed += u64::from(request.samples);
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Render cancelled".into());
    }
    progress(1.0);
    if let Some(frame) = hdr_frame {
        return Ok(Captured::Hdr(frame));
    }
    image::RgbaImage::from_raw(request.width, request.height, final_pixels)
        .map(Captured::Png)
        .ok_or_else(|| "Invalid output dimensions".into())
}

fn map_tile(
    buffer: &wgpu::Buffer,
) -> std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
    receiver
}

pub(crate) struct GpuStill<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub pipelines: &'a Pipelines,
    pub tree: Id,
    pub options: &'a Request,
}

impl StillRenderer for GpuStill<'_> {
    fn render(
        &self,
        _project: &Project,
        tree: Id,
        request: &render_engine::Request,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> Result<image::RgbaImage, String> {
        if tree != self.tree {
            return Err("The render tree is still preparing.".into());
        }
        let request = Request {
            width: request.width,
            height: request.height,
            samples: request.samples,
            time_limit: request.time_limit,
            uniforms: request.uniforms,
            ..self.options.clone()
        };
        render_pixels(
            self.device,
            self.queue,
            self.pipelines,
            &request,
            cancel,
            TILE_SIZE,
            progress,
        )
    }
}
