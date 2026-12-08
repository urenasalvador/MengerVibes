// SPDX-License-Identifier: GPL-3.0-only

//! Square render buckets: the tile size rules and the centre-out grid.

/// Square bucket sides: the viewport's, a still render's, and a still render's from 3000 px.
pub(super) const VIEWPORT_BUCKET: usize = 16;
pub(super) const STILL_BUCKET: usize = 32;
const LARGE_STILL_BUCKET: usize = 64;
const LARGE_STILL_SIDE: usize = 3000;

pub(super) struct Bucket {
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) width: usize,
    pub(super) pixels: Vec<[f32; 4]>,
    /// Sums over the samples of the albedo and the normal of the first hit, for denoising.
    pub(super) guides: Vec<[f32; 6]>,
}

impl Bucket {
    /// Square bucket side for an image. The viewport uses 16 px and halves while a worker
    /// would get fewer than 4 buckets; a still render uses 32 px (64 px from 3000 px) and
    /// halves while it would get fewer than 8, so the last buckets of a pass stay short.
    pub(super) fn tile_size(width: usize, height: usize, workers: usize, still: bool) -> (usize, usize) {
        let (mut side, per_worker) = match (still, width.max(height) >= LARGE_STILL_SIDE) {
            (false, _) => (VIEWPORT_BUCKET, 4),
            (true, false) => (STILL_BUCKET, 8),
            (true, true) => (LARGE_STILL_BUCKET, 8),
        };
        while side > 4 && width.div_ceil(side) * height.div_ceil(side) < workers * per_worker {
            side /= 2;
        }
        (side, side)
    }

    /// Square buckets taken from the centre outwards, like Blender. Each bucket carries its
    /// own position, so a saved accumulation stays valid whatever grid made it.
    pub(super) fn grid_for(width: usize, height: usize, workers: usize, still: bool) -> Vec<Self> {
        let (tile_width, tile_height) = Self::tile_size(width, height, workers, still);
        let mut buckets = Vec::new();
        for y in (0..height).step_by(tile_height) {
            let rows = tile_height.min(height - y);
            for x in (0..width).step_by(tile_width) {
                let columns = tile_width.min(width - x);
                buckets.push(Self {
                    x,
                    y,
                    width: columns,
                    pixels: vec![[0.0; 4]; columns * rows],
                    guides: vec![[0.0; 6]; columns * rows],
                });
            }
        }
        let (centre_x, centre_y) = (width as i64 / 2, height as i64 / 2);
        buckets.sort_by_key(|bucket| {
            let rows = (bucket.pixels.len() / bucket.width) as i64;
            let dx = bucket.x as i64 + bucket.width as i64 / 2 - centre_x;
            let dy = bucket.y as i64 + rows / 2 - centre_y;
            dx * dx + dy * dy
        });
        buckets
    }
}
