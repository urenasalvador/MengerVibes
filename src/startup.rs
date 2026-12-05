// SPDX-License-Identifier: GPL-3.0-only

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use winit::{dpi::PhysicalSize, event_loop::EventLoopProxy, window::Window};

use crate::Renderer;
#[cfg(windows)]
use crate::APP_NAME;

type SurfaceResult = Result<(wgpu::Instance, wgpu::Surface<'static>), String>;

pub(crate) enum Event {
    Stage(&'static str),
    CreateSurface { instance: wgpu::Instance, reply: mpsc::Sender<SurfaceResult> },
    Finished(Result<Box<Renderer>, String>),
    UpdateChecked(Result<crate::about::BuildStatus, crate::about::CheckError>),
}

pub(crate) fn create_surface(window: Arc<Window>, instance: wgpu::Instance, reply: mpsc::Sender<SurfaceResult>) {
    // Winit exposes the native window handle on its owning thread.
    let surface = instance.create_surface(window).map_err(|error| format!("GPU surface: {error}"));
    let _ = reply.send(surface.map(|surface| (instance, surface)));
}

pub(crate) struct Startup {
    pub(crate) started: Option<Instant>,
    stage: &'static str,
    error: Option<String>,
    pub(crate) next_repaint: Option<Instant>,
}

impl Default for Startup {
    fn default() -> Self {
        Self { started: None, stage: "Starting graphics…", error: None, next_repaint: None }
    }
}

impl Startup {
    pub(crate) fn start(&mut self, size: PhysicalSize<u32>, proxy: EventLoopProxy<Event>) {
        let start = Instant::now();
        self.started = Some(start);
        self.next_repaint = Some(start + Duration::from_secs(1));

        let worker = std::thread::Builder::new().name("graphics-startup".into()).spawn(move || {
            let stage = |name| {
                println!("Startup +{:.2}s: {name}", start.elapsed().as_secs_f64());
                let _ = proxy.send_event(Event::Stage(name));
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                stage("Connecting to the graphics driver");
                let instance = wgpu::Instance::default();
                let (reply, response) = mpsc::channel();
                proxy.send_event(Event::CreateSurface { instance, reply })
                    .map_err(|_| "Window closed during startup")?;
                let (instance, surface) = response.recv().map_err(|_| "Window closed during startup")??;
                pollster::block_on(Renderer::new(instance, surface, size, stage))
            })).unwrap_or_else(|panic| {
                let message = panic.downcast_ref::<String>().map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("Unknown graphics error");
                Err(message.into())
            });
            let _ = proxy.send_event(Event::Finished(result.map(Box::new)));
        });
        if let Err(error) = worker { self.fail(format!("Could not start the graphics worker: {error}")); }
    }

    pub(crate) fn set_stage(&mut self, stage: &'static str) {
        self.stage = stage;
    }

    pub(crate) fn fail(&mut self, error: String) {
        eprintln!("Graphics startup failed: {error}");
        self.error = Some(error);
        self.next_repaint = None;
    }

    pub(crate) fn paint(&self, window: &Window) {
        let elapsed = self.started.map_or(0, |start| start.elapsed().as_secs());
        let (status, detail) = if let Some(error) = &self.error {
            ("Graphics startup failed".into(), error.clone())
        } else {
            let detail = if elapsed >= 15 {
                "The graphics driver is taking longer than usual. You can close this window."
            } else {
                "Preparing the fractal viewer"
            };
            (format!("{}  ·  {elapsed}s", self.stage), detail.into())
        };
        #[cfg(windows)]
        paint_windows(window, &status, &detail);
        #[cfg(not(windows))]
        let _ = (window, status, detail);
    }
}

#[cfg(windows)]
fn paint_windows(window: &Window, status: &str, detail: &str) {
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{
            CreateSolidBrush, DEFAULT_GUI_FONT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
            DT_WORDBREAK, DeleteObject, DrawTextW, FillRect, GetDC, GetStockObject, ReleaseDC,
            SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        },
        UI::WindowsAndMessaging::GetClientRect,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else { return; };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return; };
    let hwnd = handle.hwnd.get() as _;
    // The borrowed HWND belongs to this live window. Painting and releasing its DC
    // both happen on the window's event-loop thread.
    unsafe {
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect) == 0 { return; }
        let dc = GetDC(hwnd);
        if dc.is_null() { return; }
        let background = CreateSolidBrush(0x0021_1813);
        if !background.is_null() {
            FillRect(dc, &rect, background);
            DeleteObject(background);
        }
        let font = SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
        SetBkMode(dc, TRANSPARENT as i32);

        let center = rect.bottom / 2;
        let margin = (rect.right / 16).min(80);
        let scale = window.scale_factor() as f32;
        let line = (26.0 * scale) as i32;
        let draw = |text: &str, top, bottom, color, format| {
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut bounds = RECT { left: margin, top, right: rect.right - margin, bottom };
            SetTextColor(dc, color);
            DrawTextW(dc, wide.as_ptr(), wide.len() as i32, &mut bounds, format | DT_CENTER | DT_NOPREFIX);
        };
        draw(APP_NAME, center - line * 2, center - line, 0x00ef_d459, DT_SINGLELINE | DT_VCENTER);
        draw(status, center - line, center, 0x00f2_ece4, DT_SINGLELINE | DT_VCENTER);
        draw(detail, center + line / 2, rect.bottom, 0x00bf_b1a2, DT_WORDBREAK);

        if !font.is_null() { SelectObject(dc, font); }
        ReleaseDC(hwnd, dc);
    }
}

