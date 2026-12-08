// SPDX-License-Identifier: GPL-3.0-only

//! Render jobs with no dependency on the desktop application or its event loop.

pub mod camera;
pub mod color;
pub mod cpu;
pub mod environment;
mod png;
mod principled;
pub mod sampling;
mod viewport;

use std::{sync::atomic::AtomicBool, time::Duration};

use crate::math_graph::{Id, Project};

pub use cpu::{CpuDirect, Preview, PreviewDetail, PreviewFrame, PreviewView};
pub use environment::Environment;
pub use png::{PngTarget, render_png, write_png};
pub use viewport::{
    Continuation, HdrFrame, ViewportEvent, ViewportFrame, ViewportMode, ViewportProgress, ViewportRenderer,
    ViewportRequest, ViewportSession,
};

#[derive(Clone)]
pub struct Request {
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub time_limit: Duration,
    /// Shared camera and material packet used by the existing scene format.
    pub uniforms: [f32; camera::CAMERA_UNIFORM_FLOATS],
    pub environment: Option<Environment>,
}

/// A still renderer supplies an image, independent of how the job is launched
/// or where the result is written. Progress is reported as a fraction in 0..=1.
pub trait StillRenderer {
    fn render(
        &self,
        project: &Project,
        tree: Id,
        request: &Request,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> Result<image::RgbaImage, String>;
}
