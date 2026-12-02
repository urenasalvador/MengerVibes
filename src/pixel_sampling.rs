// SPDX-License-Identifier: GPL-3.0-only

pub(crate) use mengervibes::render_engine::sampling::PixelSampling;
use mengervibes::render_engine::sampling::MASK;

pub(crate) fn blue_noise_view(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::TextureView {
    let size = wgpu::Extent3d { width: 16, height: 16, depth_or_array_layers: 32 };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Local spatiotemporal blue-noise mask"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Uint,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        texture.as_image_copy(),
        MASK,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.width * 4), rows_per_image: Some(size.height) },
        size,
    );
    texture.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() })
}
