use winit::window::{CursorGrabMode, Window};

use super::*;

impl GraphWorkspace {
    pub(crate) fn track_cursor(
        &mut self, window: &Window, mut position: PhysicalPosition<f64>, scale: f32,
    ) -> PhysicalPosition<f64> {
        if let Some(grab) = &self.canvas_grab
            && grab.mode == GrabMode::Wire
            && let Some((_, bounds)) = self.canvas_rects.iter().find(|(area, _)| *area == grab.area)
        {
            let bounds = bounds.shrink((bounds.width().min(bounds.height()) * 0.1).min(3.0));
            let scale = f64::from(scale);
            let clamp_axis = |value: f64, min: f32, max: f32| {
                let min = (f64::from(min) * scale).ceil();
                let max = (f64::from(max) * scale).floor();
                if min <= max { value.clamp(min, max) } else { value }
            };
            let clamped = PhysicalPosition::new(clamp_axis(position.x, bounds.left(), bounds.right()),
                clamp_axis(position.y, bounds.top(), bounds.bottom()));
            if clamped != position && window.set_cursor_position(clamped).is_ok() {
                position = clamped;
            }
        }
        self.cursor_position = Some(position);
        position
    }

    pub(crate) fn begin_canvas_grab(&mut self, window: &Window, ctx: &egui::Context) -> bool {
        if self.canvas_grab.is_some() {
            return false;
        }
        let Some(origin) = self.cursor_position else { return false };
        let point = origin.to_logical::<f32>(f64::from(ctx.pixels_per_point()));
        let point = egui::pos2(point.x, point.y);
        if !ctx.layer_id_at(point).is_none_or(|layer| layer.order == egui::Order::Background) {
            return false;
        }
        let Some(&(area, _)) = self.canvas_rects.iter().find(|(_, rect)| rect.contains(point)) else {
            return false;
        };
        self.grab_cursor(window, area, origin, GrabMode::Pan);
        true
    }

    fn grab_cursor(&mut self, window: &Window, area: Id, origin: PhysicalPosition<f64>, mode: GrabMode) {
        let confined = (mode != GrabMode::Wire && window.set_cursor_grab(CursorGrabMode::Locked).is_ok())
            || window.set_cursor_grab(CursorGrabMode::Confined).is_ok();
        if mode != GrabMode::Wire {
            window.set_cursor_visible(false);
        }
        self.canvas_grab = Some(CanvasGrab { area, origin, confined, mode });
    }

    pub(crate) fn begin_graph_drag(&mut self, window: &Window) {
        if self.canvas_grab.is_some() {
            return;
        }
        if let (Some(drag), Some(origin)) = (&mut self.node_drag, self.cursor_position)
            && !drag.continuous
        {
            drag.continuous = true;
            let area = drag.area;
            self.grab_cursor(window, area, origin, GrabMode::Node);
        } else if let Some(origin) = self.cursor_position
            && let Some(area) = self.links.keys().next().copied().or(self.scene_view.wire_area)
        {
            self.grab_cursor(window, area, origin, GrabMode::Wire);
        }
    }

    pub(crate) fn canvas_grabbing(&self) -> bool {
        self.canvas_grab.is_some()
    }

    pub(crate) fn hide_grab_cursor(&self) -> bool {
        self.canvas_grab.as_ref().is_some_and(|grab| grab.mode != GrabMode::Wire)
    }

    pub(crate) fn end_graph_drag(&mut self, window: &Window) {
        if let Some(grab) = &self.canvas_grab
            && grab.mode != GrabMode::Pan
        {
            let restore = grab.mode == GrabMode::Node;
            self.end_canvas_grab(window, restore);
        }
    }

    pub(crate) fn end_pan_grab(&mut self, window: &Window) -> bool {
        self.canvas_grab.as_ref().is_some_and(|grab| grab.mode == GrabMode::Pan)
            && self.end_canvas_grab(window, true)
    }

    pub(crate) fn end_canvas_grab(&mut self, window: &Window, restore_cursor: bool) -> bool {
        let Some(grab) = self.canvas_grab.take() else { return false };
        if grab.confined {
            let _ = window.set_cursor_grab(CursorGrabMode::None);
        }
        if restore_cursor {
            let _ = window.set_cursor_position(grab.origin);
            self.cursor_position = Some(grab.origin);
        }
        window.set_cursor_visible(true);
        true
    }

    pub(crate) fn forget_cursor(&mut self, window: &Window) {
        self.cursor_position = None;
        if self.canvas_grab.as_ref().is_some_and(|grab| !grab.confined) {
            self.end_canvas_grab(window, false);
        }
    }

    pub(crate) fn canvas_motion(&mut self, delta: (f64, f64), pixels_per_point: f32) -> bool {
        let Some(grab) = &self.canvas_grab else { return false };
        let mut delta = vec2(delta.0 as f32, delta.1 as f32) / pixels_per_point;
        if grab.mode == GrabMode::Node {
            if let Some(drag) = &mut self.node_drag {
                let movement = delta / drag.zoom;
                drag.position[0] += movement.x;
                drag.position[1] += movement.y;
            }
            return true;
        }
        if grab.mode == GrabMode::Wire {
            let Some(position) = self.cursor_position else { return true };
            let Some((_, rect)) = self.canvas_rects.iter().find(|(area, _)| *area == grab.area) else { return true };
            let point = position.to_logical::<f32>(f64::from(pixels_per_point));
            let edge = 6.0;
            let outward = |position: f32, delta: f32, min: f32, max: f32| {
                if position <= min + edge && delta < 0.0 || position >= max - edge && delta > 0.0 {
                    -delta
                } else {
                    0.0
                }
            };
            delta = vec2(
                outward(point.x, delta.x, rect.left(), rect.right()),
                outward(point.y, delta.y, rect.top(), rect.bottom()),
            );
        }
        let pending = self.pending_pan.get_or_insert((grab.area, Vec2::ZERO));
        if pending.0 != grab.area {
            *pending = (grab.area, Vec2::ZERO);
        }
        pending.1 += delta;
        true
    }
}
