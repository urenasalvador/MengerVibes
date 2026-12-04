// SPDX-License-Identifier: GPL-3.0-only

use std::{
    ops::Range,
    sync::mpsc,
    time::{Duration, Instant},
};


/// Tiles sent per UI frame while refining at rest. One 256 x 128 tile does not fill the GPU, so
/// measurements on an RTX 3090 (Preset 1, path tracing) gave about 1.0 s per sample at 1 tile per
/// frame, 0.75 s at 2, 0.5 s at 4 and 0.35 s at 8, with UI frames of 32, 49, 55-76 and 114 ms.
const MAX_TILES_PER_FRAME: u32 = 8;
/// A UI frame slower than this halves the tiles per frame; one faster than `RAISE_BELOW` adds one.
const LOWER_ABOVE: f32 = 0.150;
const RAISE_BELOW: f32 = 0.100;
const SETTLE_DELAY: Duration = Duration::from_millis(180);

pub(crate) struct Progress {
    pub samples: u32,
    pub tile: u32,
    pub navigation_sample: u32,
    pub interacting: bool,
    pub ready: bool,
    pub deadline: Option<Instant>,
    pub fraction: Option<f32>,
    pub elapsed: Option<Duration>,
    tiles_per_frame: u32,
    started: Option<Instant>,
    pending: Option<mpsc::Receiver<Instant>>,
}

/// Diagnostic: `MENGERVIBES_REFINE_TILES=N` forces N tiles per UI frame (no adaptation).
fn forced_tiles() -> Option<u32> {
    static FORCED: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| {
        std::env::var("MENGERVIBES_REFINE_TILES").ok().and_then(|text| text.trim().parse::<u32>().ok()).filter(|&n| n > 0)
    })
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            samples: 0,
            tile: 0,
            navigation_sample: 0,
            interacting: false,
            ready: false,
            deadline: None,
            fraction: None,
            elapsed: None,
            tiles_per_frame: MAX_TILES_PER_FRAME,
            started: None,
            pending: None,
        }
    }
}

impl Progress {
    pub fn reset(&mut self) {
        *self = Self {
            navigation_sample: self.navigation_sample,
            interacting: self.interacting,
            ..Self::default()
        };
    }

    pub fn schedule(&mut self, can_refine: bool, now: Instant) -> bool {
        if can_refine && !self.ready && self.deadline.is_none() {
            self.deadline = Some(now + SETTLE_DELAY);
        }
        can_refine && self.ready
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|deadline| deadline <= now) {
            self.deadline = None;
            self.ready = true;
            true
        } else {
            false
        }
    }

    pub fn next_tiles(
        &mut self,
        tile_count: u32,
        frame_interval: f32,
    ) -> Range<u32> {
        if let Some(forced) = forced_tiles() {
            self.tiles_per_frame = forced;
        } else if self.tile > 0 || self.samples > 0 {
            if frame_interval > LOWER_ABOVE {
                self.tiles_per_frame = (self.tiles_per_frame / 2).max(1);
            } else if frame_interval < RAISE_BELOW && self.tile % 8 == 0 {
                self.tiles_per_frame = (self.tiles_per_frame + 1).min(MAX_TILES_PER_FRAME);
            }
        }
        let end = (self.tile + self.tiles_per_frame).min(tile_count);
        self.tile..end
    }

    /// A raised sample target reopens a finished refinement, so its time is measured again.
    pub fn continue_to(&mut self, target: u32) {
        if self.samples < target && self.elapsed.is_some() {
            self.elapsed = None;
        }
    }

    pub fn submitted_tiles(&mut self, started: Instant, next_tile: u32, tile_count: u32) {
        self.started.get_or_insert(started);
        if next_tile < tile_count {
            self.tile = next_tile;
        } else {
            self.tile = 0;
            self.samples += 1;
        }
    }

    pub fn update_fraction(&mut self, progressing: bool, tile_count: u32, target: u32) {
        self.fraction = progressing.then(|| {
            let partial_pass = self.tile as f32 / tile_count.max(1) as f32;
            ((self.samples as f32 + partial_pass) / target.max(1) as f32).min(1.0)
        });
    }

    pub fn finish(&mut self, queue: &wgpu::Queue) {
        if self.started.is_none() || self.pending.is_some() || self.elapsed.is_some() {
            return;
        }
        let (send, pending) = mpsc::channel();
        queue.on_submitted_work_done(move || {
            let _ = send.send(Instant::now());
        });
        self.pending = Some(pending);
    }

    pub fn poll_completion(&mut self, device: &wgpu::Device) -> Option<bool> {
        let pending = self.pending.as_ref()?;
        let _ = device.poll(wgpu::Maintain::Poll);
        match pending.try_recv() {
            Ok(finished) => {
                self.elapsed = self.started.map(|started| finished - started);
                self.pending = None;
                Some(true)
            }
            Err(mpsc::TryRecvError::Empty) => Some(false),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                None
            }
        }
    }
}
