// SPDX-License-Identifier: GPL-3.0-only

use wgpu::*;
use std::sync::mpsc;

const GEOMETRY_FORMAT: TextureFormat = TextureFormat::Rgba16Float;

#[derive(Default)]
pub(super) struct IntelligentSampling {
    pub enabled: bool,
    resources: Option<Resources>,
}

pub(super) struct Resources {
    compute: ComputePipeline,
    allocation_layout: BindGroupLayout,
    textures: Textures,
    pipelines: [PipelineState; 2],
    view_changed: bool,
}

#[derive(Default)]
enum PipelineState {
    #[default]
    Unrequested,
    Compiling(mpsc::Receiver<Option<[RenderPipeline; 2]>>),
    Ready([RenderPipeline; 2]),
    Failed,
}

struct Textures {
    size: [u32; 2],
    geometry: TextureView,
    first_sample: Texture,
    compute_bind: BindGroup,
    allocation_bind: BindGroup,
}

impl IntelligentSampling {
    pub fn request(&mut self, device: &Device, camera: &BindGroupLayout, uniforms: &Buffer, accumulation: &Texture,
                   denoise: bool, source: std::sync::Arc<str>, wake: impl FnOnce() + Send + 'static) -> bool {
        let size = [accumulation.width(), accumulation.height()];
        let resources = self.resources.get_or_insert_with(|| Resources::new(device, uniforms, accumulation));
        if resources.view_changed || resources.textures.size != size {
            resources.textures = Textures::new(device, &resources.compute, &resources.allocation_layout, uniforms, accumulation);
            resources.view_changed = false;
        }
        let state = &mut resources.pipelines[usize::from(denoise)];
        match state {
            PipelineState::Unrequested => {
                let (send, receive) = mpsc::channel();
                let device = device.clone();
                let camera = camera.clone();
                let allocation = resources.allocation_layout.clone();
                std::thread::spawn(move || {
                    let pipelines = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        [false, true].map(|seed| Resources::create_pipeline(&device, &camera, &allocation, seed, denoise, &source))
                    })).ok();
                    let _ = send.send(pipelines);
                    wake();
                });
                *state = PipelineState::Compiling(receive);
                false
            }
            PipelineState::Compiling(receiver) => match receiver.try_recv() {
                Ok(Some(pipelines)) => { *state = PipelineState::Ready(pipelines); true }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => { *state = PipelineState::Failed; false }
                Err(mpsc::TryRecvError::Empty) => false,
            },
            PipelineState::Ready(_) => true,
            PipelineState::Failed => false,
        }
    }

    pub fn status(&self, denoise: bool) -> Option<&'static str> {
        let state = &self.resources.as_ref()?.pipelines[usize::from(denoise)];
        match state {
            PipelineState::Compiling(_) => Some("Preparing guided sampling"),
            PipelineState::Failed => Some("Guided sampling is unavailable"),
            _ => None,
        }
    }

    pub fn invalidate_view(&mut self) {
        if let Some(resources) = &mut self.resources { resources.view_changed = true; }
    }

    pub fn resources(&self) -> Option<&Resources> { self.resources.as_ref() }
}

impl Resources {
    fn new(device: &Device, uniforms: &Buffer, accumulation: &Texture) -> Self {
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("Ray allocation"),
            source: ShaderSource::Wgsl(include_str!("ray_allocation.wgsl").into()),
        });
        let compute = device.create_compute_pipeline(&ComputePipelineDescriptor {
            label: Some("Ray allocation"), layout: None, module: &shader, entry_point: Some("allocate"),
            compilation_options: Default::default(), cache: None,
        });
        let allocation_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Read ray allocation"),
            entries: &[BindGroupLayoutEntry {
                binding: 0, visibility: ShaderStages::FRAGMENT, count: None,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Uint,
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
            }],
        });
        let textures = Textures::new(device, &compute, &allocation_layout, uniforms, accumulation);
        Self { compute, allocation_layout, textures, pipelines: Default::default(), view_changed: false }
    }

    fn create_pipeline(device: &Device, camera: &BindGroupLayout, allocation: &BindGroupLayout,
                       seed: bool, denoise: bool, source: &str) -> RenderPipeline {
        let mut groups = vec![camera];
        if !seed { groups.push(allocation); }
        let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("Guided viewport layout"), bind_group_layouts: &groups, push_constant_ranges: &[],
        });
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("Guided viewport shader"), source: ShaderSource::Wgsl(source.into()),
        });
        let entry = match (seed, denoise) {
            (true, false) => "fs_guided_seed",
            (true, true) => "fs_guided_seed_denoise",
            (false, false) => "fs_guided",
            (false, true) => "fs_guided_denoise",
        };
        let target = Some(ColorTargetState {
            format: GEOMETRY_FORMAT,
            blend: (!seed).then_some(BlendState {
                color: BlendComponent { src_factor: BlendFactor::SrcAlpha, dst_factor: BlendFactor::OneMinusSrcAlpha,
                    operation: BlendOperation::Add },
                alpha: BlendComponent::REPLACE,
            }),
            write_mask: ColorWrites::ALL,
        });
        let targets = vec![target; 1 + usize::from(seed) + 2 * usize::from(denoise)];
        device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Guided viewport"), layout: Some(&layout),
            vertex: VertexState { module: &shader, entry_point: Some("vs_main"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(FragmentState { module: &shader, entry_point: Some(entry), targets: &targets, compilation_options: Default::default() }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview: None, cache: None,
        })
    }

    pub fn bind(&self, pass: &mut RenderPass<'_>, seed: bool, denoise: bool) {
        let PipelineState::Ready(pipelines) = &self.pipelines[usize::from(denoise)] else {
            unreachable!("Guided rendering starts only when its pipelines are ready")
        };
        pass.set_pipeline(&pipelines[usize::from(seed)]);
        if !seed { pass.set_bind_group(1, &self.textures.allocation_bind, &[]); }
    }

    pub fn geometry(&self) -> &TextureView { &self.textures.geometry }

    pub fn save_first_sample(&self, encoder: &mut CommandEncoder, accumulation: &Texture, [width, height]: [u32; 2]) {
        encoder.copy_texture_to_texture(accumulation.as_image_copy(), self.textures.first_sample.as_image_copy(),
            Extent3d { width, height, depth_or_array_layers: 1 });
    }

    pub fn allocate(&self, encoder: &mut CommandEncoder, size: [u32; 2]) {
        self.encode_allocation(encoder, size, None);
    }

    fn encode_allocation(&self, encoder: &mut CommandEncoder, [width, height]: [u32; 2],
                         timestamp_writes: Option<ComputePassTimestampWrites<'_>>) {
        let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor { label: Some("Allocate viewport rays"), timestamp_writes });
        pass.set_pipeline(&self.compute);
        pass.set_bind_group(0, &self.textures.compute_bind, &[]);
        pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
    }
}

impl Textures {
    fn new(device: &Device, compute: &ComputePipeline, allocation_layout: &BindGroupLayout, uniforms: &Buffer, accumulation: &Texture) -> Self {
        let [width, height] = [accumulation.width(), accumulation.height()];
        let texture = |label, format, usage| device.create_texture(&TextureDescriptor {
            label: Some(label), size: Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
            format, usage: usage | TextureUsages::TEXTURE_BINDING, view_formats: &[],
        });
        let geometry = texture("Viewport guide geometry", GEOMETRY_FORMAT, TextureUsages::RENDER_ATTACHMENT)
            .create_view(&Default::default());
        let first_sample = texture("First uniform sample", GEOMETRY_FORMAT, TextureUsages::COPY_DST);
        let first_sample_view = first_sample.create_view(&Default::default());
        let mean_view = accumulation.create_view(&Default::default());
        let allocation = texture("Viewport ray counts", TextureFormat::R32Uint, TextureUsages::STORAGE_BINDING | TextureUsages::COPY_SRC);
        let allocation_view = allocation.create_view(&Default::default());
        let compute_bind = device.create_bind_group(&BindGroupDescriptor {
            label: Some("Generate ray allocation"), layout: &compute.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry { binding: 0, resource: BindingResource::TextureView(&geometry) },
                BindGroupEntry { binding: 1, resource: BindingResource::TextureView(&allocation_view) },
                BindGroupEntry { binding: 2, resource: uniforms.as_entire_binding() },
                BindGroupEntry { binding: 3, resource: BindingResource::TextureView(&first_sample_view) },
                BindGroupEntry { binding: 4, resource: BindingResource::TextureView(&mean_view) },
            ],
        });
        let allocation_bind = device.create_bind_group(&BindGroupDescriptor {
            label: Some("Read ray allocation"), layout: allocation_layout,
            entries: &[BindGroupEntry { binding: 0, resource: BindingResource::TextureView(&allocation_view) }],
        });
        Self {
            size: [width, height], geometry, first_sample, compute_bind, allocation_bind,
        }
    }
}

