// SPDX-License-Identifier: GPL-3.0-only

use std::{path::{Path, PathBuf}, sync::{Arc, OnceLock}};

#[cfg(windows)]
pub(super) fn choose_file(window: Option<&winit::window::Window>) -> Result<Option<PathBuf>, String> {
    crate::file_dialog::choose(
        window,
        crate::file_dialog::Mode::Open,
        "Open HDRI panorama",
        "Radiance HDR (*.hdr)\0*.hdr\0",
        None,
    )
}

#[derive(Clone, PartialEq)]
pub(super) struct Panorama {
    pub path: PathBuf,
    pub texture: Environment,
    pub embedded: bool,
    pub bytes: Arc<[u8]>,
}

#[derive(Clone)]
pub(super) struct Environment {
    light: Arc<PanoramaImage>,
    background: Option<Arc<PanoramaImage>>,
    #[cfg(test)]
    importance_override: Option<Arc<PanoramaImage>>,
}

struct PanoramaImage {
    pixels: Arc<image::Rgb32FImage>,
    cpu: mengervibes::render_engine::Environment,
    textures: OnceLock<PanoramaTextures>,
}

struct PanoramaTextures {
    view: wgpu::TextureView,
    importance: wgpu::TextureView,
    irradiance: wgpu::TextureView,
}

impl PanoramaImage {
    fn textures(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> &PanoramaTextures {
        self.textures.get_or_init(|| upload_panorama(device, queue, &self.pixels, &self.cpu))
    }
}

impl PartialEq for Environment {
    fn eq(&self, other: &Self) -> bool {
        fn same_image(a: &Option<Arc<PanoramaImage>>, b: &Option<Arc<PanoramaImage>>) -> bool {
            match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
        }
        #[cfg(test)]
        if !same_image(&self.importance_override, &other.importance_override) {
            return false;
        }
        Arc::ptr_eq(&self.light, &other.light)
            && same_image(&self.background, &other.background)
    }
}

impl Environment {
    pub(super) fn from_pixels(pixels: image::Rgb32FImage) -> Self {
        let pixels = Arc::new(pixels);
        Self {
            light: Arc::new(PanoramaImage {
                cpu: mengervibes::render_engine::Environment::new(pixels.clone(), None),
                pixels,
                textures: OnceLock::new(),
            }),
            background: None,
            #[cfg(test)]
            importance_override: None,
        }
    }

    pub(super) fn for_scene(light: Option<&Self>, background: Option<&Self>) -> Option<Self> {
        let mut result = light.or(background)?.clone();
        result.background = background.map(|environment| environment.light.clone());
        Some(result)
    }

    pub(super) fn cpu(&self) -> mengervibes::render_engine::Environment {
        self.light.cpu.with_background(
            self.background.as_ref().map(|image| image.pixels.clone()),
        )
    }
}

#[cfg(test)]
impl Environment {
    pub fn without_importance(&self, fallback: &Self) -> Self {
        Self { importance_override: Some(fallback.light.clone()), ..self.clone() }
    }

    pub fn has_gpu_textures(&self) -> bool {
        self.light.textures.get().is_some()
            || self.background.as_ref().is_some_and(|image| image.textures.get().is_some())
    }
}

impl Panorama {
    pub fn load(path: &Path) -> Result<Self, String> {
        let path = std::path::absolute(path).map_err(|error| error.to_string())?;
        let bytes: Arc<[u8]> = std::fs::read(&path).map_err(|error| error.to_string())?.into();
        let mut panorama = Self::embedded(bytes)?;
        panorama.path = path;
        panorama.embedded = false;
        Ok(panorama)
    }

    pub fn embedded(bytes: Arc<[u8]>) -> Result<Self, String> {
        let reader = image::ImageReader::new(std::io::Cursor::new(bytes.as_ref()));
        let texture = Self::decode(reader)?;
        Ok(Self { path: "Project HDRI.hdr".into(), texture, embedded: true, bytes })
    }

    fn decode<R: std::io::BufRead + std::io::Seek>(mut reader: image::ImageReader<R>) -> Result<Environment, String> {
        reader.set_format(image::ImageFormat::Hdr);
        let cap = 8192;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(cap);
        limits.max_image_height = Some(cap / 2);
        reader.limits(limits);
        let pixels = reader.decode().map_err(|error| error.to_string())?.into_rgb32f();
        let (width, height) = pixels.dimensions();
        if width == 0 || height == 0 || width != height * 2 {
            return Err("Expected a 2:1 equirectangular Radiance HDR image.".into());
        }
        Ok(Environment::from_pixels(pixels))
    }
}

pub(super) fn from_rgb(width: u32, height: u32, rgb: &[f32]) -> Environment {
    Environment::from_pixels(image::Rgb32FImage::from_raw(width, height, rgb.to_vec()).expect("valid panorama dimensions"))
}

fn upload_panorama(device: &wgpu::Device, queue: &wgpu::Queue, pixels: &image::Rgb32FImage,
    cpu: &mengervibes::render_engine::Environment) -> PanoramaTextures {
    let cap = device.limits().max_texture_dimension_2d;
    let scaled;
    let pixels = if pixels.width() > cap {
        scaled = image::imageops::resize(pixels, cap, cap / 2, image::imageops::FilterType::Triangle);
        &scaled
    } else {
        pixels
    };
    let (width, height) = pixels.dimensions();
    let rgb = pixels.as_raw();
    let [columns, rows] = [width.min(512), height.min(256)];
    let table = mengervibes::render_engine::environment::importance_table(width, height, columns, rows, rgb);
    let importance = match table {
        Some(entries) => upload_rgba(device, queue, "Environment importance", columns, rows, entries.into_iter().flatten()),
        None => upload_rgba(device, queue, "Environment importance disabled", 1, 1, [0.0; 4]),
    };
    let rgba = rgb.chunks_exact(3).flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 1.0]);
    let view = upload_rgba(device, queue, "Environment panorama", width, height, rgba);
    // The same diffuse irradiance map the CPU viewport reads, so both engines light the
    // ambient term identically and without sampling noise.
    let (columns, rows, texels) = cpu.irradiance_texels();
    let irradiance = upload_rgba(device, queue, "Environment irradiance", columns, rows,
        texels.iter().flat_map(|texel| [texel[0], texel[1], texel[2], 1.0]));
    PanoramaTextures { view, importance, irradiance }
}

fn upload_rgba(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, width: u32, height: u32,
    values: impl IntoIterator<Item = f32>,
) -> wgpu::TextureView {
    let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label), size, mip_level_count: 1, sample_count: 1,
        dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let bytes: Vec<u8> = values.into_iter().flat_map(f32::to_le_bytes).collect();
    queue.write_texture(texture.as_image_copy(), &bytes, wgpu::TexelCopyBufferLayout {
        offset: 0, bytes_per_row: Some(width * 16), rows_per_image: Some(height),
    }, size);
    texture.create_view(&Default::default())
}

pub(super) fn layout(device: &wgpu::Device, dynamic: bool) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Camera and HDRI"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: dynamic,
                    min_binding_size: wgpu::BufferSize::new(super::CAMERA_UNIFORM_BYTES),
                },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2, multisampled: false,
                },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false,
                },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2, multisampled: false,
                },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2, multisampled: false,
                },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2, multisampled: false,
                },
            },
        ],
    })
}

pub(super) fn bind(device: &wgpu::Device, queue: &wgpu::Queue, layout: &wgpu::BindGroupLayout, camera: &wgpu::Buffer, environment: &Environment, blue_noise: &wgpu::TextureView) -> wgpu::BindGroup {
    let light = environment.light.textures(device, queue);
    let background = environment.background.as_ref().map_or(light, |image| image.textures(device, queue));
    let importance = &light.importance;
    #[cfg(test)]
    let importance = environment.importance_override.as_ref().map_or(importance, |image| &image.textures(device, queue).importance);
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Camera and HDRI"), layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: camera, offset: 0, size: wgpu::BufferSize::new(super::CAMERA_UNIFORM_BYTES),
            }) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&light.view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(blue_noise) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(importance) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&background.view) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&light.irradiance) },
        ],
    })
}

#[cfg(test)]
mod tests {
    use mengervibes::render_engine::environment::{cell_solid_angle, importance_table};

    #[test]
    fn importance_alias_matches_solid_angle_pdf() {
        let (columns, rows) = (8, 4);
        let count = (columns * rows) as usize;
        let mut panorama = vec![0.0; 3 * count];
        let bright = 10;
        panorama[bright * 3..bright * 3 + 3].fill(100.0);
        let table = importance_table(columns, rows, columns, rows, &panorama).unwrap();
        let mut sampled_mass = vec![0.0; count];
        for (index, entry) in table.iter().enumerate() {
            sampled_mass[index] += f64::from(entry[0]) / count as f64;
            sampled_mass[entry[1] as usize] += (1.0 - f64::from(entry[0])) / count as f64;
        }
        let mut integrated = 0.0;
        for (index, entry) in table.iter().enumerate() {
            let mass = f64::from(entry[2]) * cell_solid_angle(index as u32 / columns, columns, rows);
            assert!(mass > 0.0);
            assert!((mass - sampled_mass[index]).abs() < 1e-6);
            integrated += mass;
        }
        assert!((integrated - 1.0).abs() < 1e-6);
        assert!(sampled_mass[bright] > 0.98);
        assert!(sampled_mass[0] < sampled_mass[8]);
        panorama.fill(1.0);
        assert!(importance_table(columns, rows, columns, rows, &panorama).is_none());
    }
}
