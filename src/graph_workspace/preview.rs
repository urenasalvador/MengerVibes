// SPDX-License-Identifier: GPL-3.0-only

/// Darkens everything under the header while a PNG render runs, and takes its clicks. The
/// header keeps the progress bar and Cancel render. A PNG preview is painted at full
/// brightness in its own rectangle (the render frame), and only the rest is darkened.
/// The preview zooms with the wheel (towards the cursor), pans by dragging, fits with a double
/// click, F or 0, and keys 1 to 9 give N:1 (1 is one image pixel per screen pixel, also the
/// 1:1 button), centred on the cursor when it is over the preview; all without re-rendering.
pub(super) fn dim_below(ctx: &egui::Context, top: f32, frame: Option<egui::Rect>, job: &mut crate::RenderJob, image_size: [u32; 2]) {
    let screen = ctx.screen_rect();
    let ppp = ctx.pixels_per_point();
    let area = egui::Rect::from_min_max(egui::pos2(screen.left(), top), screen.right_bottom());
    egui::Area::new(egui::Id::new("render_dim"))
        .order(egui::Order::Foreground)
        .fixed_pos(area.min)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(area.size(), egui::Sense::click_and_drag());
            let shade = egui::Color32::from_black_alpha(150);
            let Some(frame) = frame.map(|frame| frame.intersect(rect)).filter(|frame| frame.is_positive()) else {
                ui.painter().rect_filled(rect, 0.0, shade);
                return;
            };
            let font = egui::FontId::proportional(14.0);
            let [image_width, image_height] = image_size.map(|side| side as f32);
            // One image pixel per screen pixel.
            let one_to_one = image_width / (frame.width() * ppp).max(1.0);
            let max_zoom = (one_to_one * 9.0).max(2.0);
            let response = ui.interact(frame, egui::Id::new("render_preview_zoom"), egui::Sense::click_and_drag());
            let mut fit = response.double_clicked()
                || ui.input(|input| input.key_pressed(egui::Key::F) || input.key_pressed(egui::Key::Num0));
            const DIGITS: [egui::Key; 9] = [
                egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4, egui::Key::Num5,
                egui::Key::Num6, egui::Key::Num7, egui::Key::Num8, egui::Key::Num9,
            ];
            // Zoom N:1 and whether it is centred on the cursor (keys) or on the view (button).
            let mut actual: Option<(f32, bool)> = ui
                .input(|input| DIGITS.iter().position(|key| input.key_pressed(*key)))
                .map(|index| ((index + 1) as f32, true));
            let anchor = response.hover_pos().map_or((0.5, 0.5), |at| {
                ((at.x - frame.min.x) / frame.width(), (at.y - frame.min.y) / frame.height())
            });
            let apply_actual = |state: &mut crate::PreviewZoom, factor: f32, at_cursor: bool| {
                let (fx, fy) = if at_cursor { anchor } else { (0.5, 0.5) };
                zoom_preview(state, one_to_one * factor, fx, fy, max_zoom);
            };
            if response.hovered() && job.preview.is_some() {
                let scroll = ui.input(|input| input.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    let at = response.hover_pos().unwrap_or(frame.center());
                    let (fx, fy) = ((at.x - frame.min.x) / frame.width(), (at.y - frame.min.y) / frame.height());
                    let current = job.zoom.zoom;
                    zoom_preview(&mut job.zoom, current * (scroll * 0.002).exp(), fx, fy, max_zoom);
                }
            }
            if response.dragged() && job.preview.is_some() {
                let delta = response.drag_delta();
                let span = 1.0 / job.zoom.zoom;
                job.zoom.center[0] -= delta.x / frame.width() * span;
                job.zoom.center[1] -= delta.y / frame.height() * span;
                let current = job.zoom.zoom;
                zoom_preview(&mut job.zoom, current, 0.5, 0.5, max_zoom);
            }
            if fit { job.zoom = Default::default(); }
            if let Some((factor, at_cursor)) = actual.take() { apply_actual(&mut job.zoom, factor, at_cursor); }
            let half = 0.5 / job.zoom.zoom;
            let [u0, v0, u1, v1] = [job.zoom.center[0] - half, job.zoom.center[1] - half, job.zoom.center[0] + half, job.zoom.center[1] + half];
            let to_screen = |u: f32, v: f32| egui::pos2(
                frame.min.x + (u - u0) / (u1 - u0) * frame.width(),
                frame.min.y + (v - v0) / (v1 - v0) * frame.height(),
            );
            let painter = ui.painter().with_clip_rect(frame);
            let whole = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
            match &job.preview {
                Some(texture) => {
                    painter.image(texture.id(), frame, egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1)), egui::Color32::WHITE);
                }
                None => {
                    painter.rect_filled(frame, 0.0, egui::Color32::from_gray(20));
                    painter.text(frame.center(), egui::Align2::CENTER_CENTER,
                        "Rendering… waiting for the first pass", font, egui::Color32::from_gray(200));
                }
            }
            // The full-resolution crop only while it covers the whole view; otherwise the whole
            // (reduced) preview shows until a new crop arrives, never a misplaced patch.
            let covered = |region: &[f32; 4]| {
                region[0] <= u0 + 1e-4 && region[1] <= v0 + 1e-4 && region[2] >= u1 - 1e-4 && region[3] >= v1 - 1e-4
            };
            if let Some((texture, region)) = job.detail.as_ref().filter(|(_, region)| covered(region)) {
                let rect = egui::Rect::from_min_max(to_screen(region[0], region[1]), to_screen(region[2], region[3]));
                painter.image(texture.id(), rect, whole, egui::Color32::WHITE);
            }
            // The buckets being traced, outlined like the viewport's (white, 1 px).
            for [x0, y0, x1, y1] in &job.preview_buckets {
                painter.rect_stroke(egui::Rect::from_min_max(to_screen(*x0, *y0), to_screen(*x1, *y1)), 0.0,
                    egui::Stroke::new(1.0_f32, egui::Color32::WHITE), egui::StrokeKind::Inside);
            }
            // Ask the render for the visible part at full resolution once the zoom shows more
            // than the reduced preview holds, and only while that part is not too large.
            if let Some(reduced_width) = job.preview.as_ref().map(|texture| texture.size()[0] as f32) {
                let (width, height) = (u1 - u0, v1 - v0);
                let expanded = [u0 - 0.5 * width, v0 - 0.5 * height, u1 + 0.5 * width, v1 + 0.5 * height]
                    .map(|fraction| fraction.clamp(0.0, 1.0));
                let pixels = (expanded[2] - expanded[0]) * image_width * (expanded[3] - expanded[1]) * image_height;
                let wanted = image_width > reduced_width * 1.01
                    && frame.width() * ppp * job.zoom.zoom > reduced_width
                    && pixels <= 16_000_000.0;
                if wanted {
                    let kept = job.requested.is_some_and(|region| {
                        region[0] <= u0 && region[1] <= v0 && region[2] >= u1 && region[3] >= v1
                            && region[2] - region[0] <= 3.0 * width
                    });
                    if !kept {
                        job.view.set(Some(expanded));
                        job.requested = Some(expanded);
                    }
                } else if job.requested.take().is_some() {
                    job.view.set(None);
                    job.detail = None;
                }
            }
            let corner = |index: f32| egui::Rect::from_min_size(frame.min + egui::vec2(6.0 + index * 40.0, 6.0), egui::vec2(36.0, 20.0));
            if ui.put(corner(0.0), egui::Button::new("Fit")).on_hover_text("Fit · 0 / F / double click").clicked() { fit = true; }
            if ui.put(corner(1.0), egui::Button::new("1:1")).on_hover_text("1:1 · key 1 (keys 1-9 give N:1)").clicked() { actual = Some((1.0, false)); }
            if fit { job.zoom = Default::default(); }
            if let Some((factor, at_cursor)) = actual.take() { apply_actual(&mut job.zoom, factor, at_cursor); }
            // The shortcuts, outside the image: under the frame, or above it when there is no room.
            let help = "Wheel: zoom · Drag: pan · 0 / F / double click: fit · 1-9: N:1 (1 = 1:1)";
            let help_y = if frame.max.y + 20.0 <= rect.max.y { Some(frame.max.y + 4.0) }
                else if frame.min.y - 20.0 >= rect.min.y { Some(frame.min.y - 20.0) } else { None };
            if let Some(y) = help_y {
                ui.painter().text(egui::pos2(frame.center().x, y), egui::Align2::CENTER_TOP, help,
                    egui::FontId::proportional(12.0), egui::Color32::from_gray(190));
            }
            for (min, max) in [
                (rect.min, egui::pos2(rect.max.x, frame.min.y)),
                (egui::pos2(rect.min.x, frame.max.y), rect.max),
                (egui::pos2(rect.min.x, frame.min.y), egui::pos2(frame.min.x, frame.max.y)),
                (egui::pos2(frame.max.x, frame.min.y), egui::pos2(rect.max.x, frame.max.y)),
            ] {
                let strip = egui::Rect::from_min_max(min, max);
                if strip.is_positive() { ui.painter().rect_filled(strip, 0.0, shade); }
            }
        });
}

/// Sets the preview zoom keeping the image point under `(fx, fy)` (fractions of the frame)
/// fixed, and keeps the view inside the image.
fn zoom_preview(state: &mut crate::PreviewZoom, zoom: f32, fx: f32, fy: f32, max_zoom: f32) {
    let zoom = zoom.clamp(1.0, max_zoom);
    let half = 0.5 / state.zoom;
    let anchor = [state.center[0] - half + fx / state.zoom, state.center[1] - half + fy / state.zoom];
    state.zoom = zoom;
    let new_half = 0.5 / zoom;
    for (axis, anchor, fraction) in [(0, anchor[0], fx), (1, anchor[1], fy)] {
        let start = anchor - fraction / zoom;
        state.center[axis] = (start + new_half).clamp(new_half, 1.0 - new_half);
    }
}
