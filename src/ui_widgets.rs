//! Small egui widgets shared by the panels and the node workspace.

pub(crate) fn color_edit_button(ui: &mut egui::Ui, color: &mut [f32; 3]) {
    // The RGB widget converts through HSV even when it only paints the swatch.
    let mut edited = *color;
    if ui.color_edit_button_rgb(&mut edited).changed() {
        *color = edited;
    }
}

pub(crate) fn precision_slider(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, label: &str, logarithmic: bool, degree_step: bool) -> egui::Response {
    let lo = *range.start();
    let hi = *range.end();
    let log_floor = if lo == 0.0 { 0.0001 } else { lo };
    let (shift, dx) = ui.input(|i| (i.modifiers.shift, i.pointer.delta().x));
    let track_origin = ui.next_widget_position();
    let track_width = ui.spacing().slider_width.max(1.0);
    let ctx = ui.ctx();
    // The slider and its numeric field are separate drag targets. Only the track
    // needs custom handling. The numeric field already supports Shift.
    let track = ctx.dragged_id().or_else(|| ctx.drag_stopped_id())
        .and_then(|id| ctx.read_response(id))
        .filter(|r| {
            (r.rect.left() - track_origin.x).abs() < 1.0
                && (r.rect.width() - track_width).abs() < 1.0
                && r.rect.y_range().contains(track_origin.y + 1.0)
        });
    let fine_value = track.and_then(|track| {
        let fine_id = track.id.with("precision_drag");
        let started = ctx.drag_started_id() == Some(track.id);
        let stopped = ctx.drag_stopped_id() == Some(track.id);
        let relative = ctx.data_mut(|data| {
            let relative = shift || (!started && data.get_temp::<bool>(fine_id).unwrap_or(false));
            data.insert_temp(fine_id, relative && !stopped);
            relative
        });
        relative.then(|| {
            let sensitivity = if shift { 0.1 } else { 1.0 };
            let motion = if started { 0.0 } else { dx * sensitivity / track_width };
            if motion == 0.0 {
                *value
            } else if logarithmic {
                let next = value.max(log_floor) * ((hi / log_floor).ln() * motion).exp();
                if lo == 0.0 && next < log_floor { 0.0 } else { next }
            } else {
                *value + (hi - lo) * motion
            }
        })
    });
    let step = if degree_step { 1.0 } else { crate::numeric_wheel::slider_step(f64::from(lo), f64::from(hi)) };
    // The label sits outside the slider, so the wheel changes the value only over the track
    // and the number, not over the label text.
    ui.horizontal(|ui| {
        let mut slider = egui::Slider::from_get_set(f64::from(lo)..=f64::from(hi), |edit| {
            if let Some(edited) = edit {
                *value = fine_value.unwrap_or(edited as f32).clamp(lo, hi);
            }
            f64::from(*value)
        }).logarithmic(logarithmic).clamping(egui::SliderClamping::Edits);
        if logarithmic && lo == 0.0 {
            slider = slider.smallest_positive(f64::from(log_floor)).smart_aim(false);
        }
        if degree_step { slider = slider.step_by(if shift { 0.1 } else { 1.0 }).fixed_decimals(1).suffix("°"); }
        let response = ui.add(slider);
        let response = crate::numeric_wheel::apply(ui, response, value, range, step);
        if !label.is_empty() { ui.label(label); }
        response
    }).inner
}
