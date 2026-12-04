// SPDX-License-Identifier: GPL-3.0-only

use std::ops::RangeInclusive;

use egui::{DragValue, Event, MouseWheelUnit, Response, Slider, Ui, emath::Numeric};
use mengervibes::math_graph::{MathType, PortShape};
use serde_json::Value;

const POINTS_PER_TICK: f64 = 40.0;

fn take_steps(ui: &Ui, response: &Response) -> f64 {
    if !response.enabled() || !ui.rect_contains_pointer(response.rect) {
        return 0.0;
    }
    ui.input_mut(|input| {
        let mut steps = 0.0;
        input.events.retain(|event| {
            let Event::MouseWheel {
                unit,
                delta,
                modifiers,
            } = event
            else {
                return true;
            };
            if delta.y == 0.0 || modifiers.alt || modifiers.mac_cmd {
                return true;
            }
            let ticks = match unit {
                MouseWheelUnit::Point => f64::from(delta.y) / POINTS_PER_TICK,
                MouseWheelUnit::Line | MouseWheelUnit::Page => f64::from(delta.y),
            };
            let multiplier = match (modifiers.shift, modifiers.ctrl) {
                (true, false) => 0.1,
                (false, true) => 10.0,
                _ => 1.0,
            };
            steps += ticks * multiplier;
            false
        });
        // egui spreads one wheel tick over several frames, so the panel would keep scrolling
        // in the frames after the tick that changed the value. While the pointer is on the
        // field, none of that reaches the scroll area. Alt + wheel, which the field leaves
        // alone, still scrolls.
        if !input.modifiers.alt && !input.modifiers.mac_cmd {
            input.raw_scroll_delta = egui::Vec2::ZERO;
            input.smooth_scroll_delta = egui::Vec2::ZERO;
        }
        steps
    })
}

fn integer_delta(ui: &Ui, response: &Response, delta: f64) -> f64 {
    let id = response.id.with("wheel_fraction");
    ui.data_mut(|data| {
        let total = delta + data.get_temp::<f64>(id).unwrap_or_default();
        let rounded = total.round();
        let whole = if (total - rounded).abs() < 1.0e-9 {
            rounded
        } else {
            total.trunc()
        };
        data.insert_temp(id, total - whole);
        whole
    })
}

pub(crate) fn slider_step(min: f64, max: f64) -> f64 {
    let span = max - min;
    if span.is_finite() && span > 0.0 {
        10.0_f64.powf((span / 100.0).log10().round())
    } else {
        1.0
    }
}

pub(crate) fn apply<T: Numeric>(
    ui: &Ui,
    mut response: Response,
    value: &mut T,
    range: RangeInclusive<T>,
    step: f64,
) -> Response {
    let mut delta = take_steps(ui, &response) * step;
    if delta == 0.0 {
        return response;
    }
    if T::INTEGRAL {
        delta = integer_delta(ui, &response, delta);
    }
    let next = (value.to_f64() + delta).clamp(range.start().to_f64(), range.end().to_f64());
    let next = T::from_f64(next);
    if next != *value {
        *value = next;
        response.mark_changed();
        ui.ctx().request_repaint();
    }
    response
}

/// A slider whose label sits outside it: the wheel changes the value only over the track and
/// the number, not over the label text.
pub(crate) fn slider<T: Numeric>(
    ui: &mut Ui,
    value: &mut T,
    range: RangeInclusive<T>,
    step: f64,
    label: &str,
    configure: impl FnOnce(Slider<'_>) -> Slider<'_>,
) -> Response {
    ui.horizontal(|ui| {
        let response = ui.add(configure(Slider::new(value, range.clone())));
        let response = apply(ui, response, value, range, step);
        if !label.is_empty() {
            ui.label(label);
        }
        response
    })
    .inner
}

pub(crate) fn drag<T: Numeric>(
    ui: &mut Ui,
    value: &mut T,
    range: RangeInclusive<T>,
    step: f64,
    configure: impl FnOnce(DragValue<'_>) -> DragValue<'_>,
) -> Response {
    let response = ui.add(configure(DragValue::new(value).range(range.clone())));
    apply(ui, response, value, range, step)
}

pub(crate) fn choices(
    ui: &mut Ui,
    label: &str,
    value: &mut u32,
    choices: &[u32],
    format: impl Fn(u32) -> String,
) -> Response {
    let response = egui::ComboBox::from_label(label)
        .selected_text(format(*value))
        .show_ui(ui, |ui| {
            for &choice in choices {
                ui.selectable_value(value, choice, format(choice));
            }
        })
        .response;
    let Some(mut index) = choices.iter().position(|item| item == value) else {
        return response;
    };
    let response = apply(ui, response, &mut index, 0..=choices.len() - 1, 1.0);
    *value = choices[index];
    response
}

/// Adjust a scalar JSON field. An empty field can start from its effective default.
pub(crate) fn json_step(
    ui: &Ui,
    response: &Response,
    draft: &mut String,
    shape: &PortShape,
    default: Option<&Value>,
) -> bool {
    let integer = match shape {
        PortShape::Integer | PortShape::Typed(MathType::I32 | MathType::I64) => true,
        PortShape::Scalar | PortShape::Typed(MathType::Float { .. }) => false,
        _ => return false,
    };
    let steps = take_steps(ui, response);
    if steps == 0.0 {
        return false;
    }
    let parsed;
    let value = if draft.trim().is_empty() {
        default
    } else {
        parsed = serde_json::from_str::<Value>(draft).ok();
        parsed.as_ref()
    };
    let Some(Value::Number(number)) = value else {
        return false;
    };
    let next = if integer {
        let Some(current) = number.as_i64() else {
            return false;
        };
        let delta = integer_delta(ui, response, steps) as i64;
        let next = current.saturating_add(delta);
        let next = if matches!(shape, PortShape::Typed(MathType::I32)) {
            next.clamp(i64::from(i32::MIN), i64::from(i32::MAX))
        } else {
            next
        };
        if next == current {
            return false;
        }
        next.to_string()
    } else {
        let Some(current) = number.as_f64() else {
            return false;
        };
        let next = steps.mul_add(0.1, current);
        if next == current || !next.is_finite() {
            return false;
        }
        // Remove binary arithmetic noise without changing the field's meaningful precision.
        let decimal = format!("{next:.14e}");
        decimal.parse::<f64>().unwrap_or(next).to_string()
    };
    *draft = next;
    ui.ctx().request_repaint();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{CentralPanel, Context, Modifiers, Pos2, RawInput, Rect, vec2};

    #[test]
    fn hovered_fields_use_normal_micro_and_macro_steps_without_a_click() {
        let context = Context::default();
        let mut value = 1.0_f64;
        let mut count = 2_u32;
        let mut draw = |events| {
            let mut scalar = Rect::NOTHING;
            let mut integer = Rect::NOTHING;
            let _ = context.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, 180.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        scalar = drag(ui, &mut value, 0.0..=9.0, 0.1, |field| field).rect;
                        integer = drag(ui, &mut count, 0..=20, 1.0, |field| field).rect;
                    });
                },
            );
            (
                scalar.center(),
                integer.center(),
                value,
                count,
                context.input(|i| i.raw_scroll_delta),
            )
        };
        let (scalar, integer, ..) = draw(vec![]);
        let wheel = |delta, modifiers| Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, delta),
            modifiers,
        };
        for (delta, modifiers, expected) in [
            (1.0, Modifiers::NONE, 1.1),
            (-1.0, Modifiers::SHIFT, 1.09),
            (1.0, Modifiers::CTRL, 2.09),
        ] {
            let (_, _, value, _, unhandled) =
                draw(vec![Event::PointerMoved(scalar), wheel(delta, modifiers)]);
            assert!((value - expected).abs() < 1.0e-9);
            assert_eq!(unhandled, egui::Vec2::ZERO);
        }
        for step in 1..=10 {
            let (_, _, _, count, _) = draw(vec![
                Event::PointerMoved(integer),
                wheel(1.0, Modifiers::SHIFT),
            ]);
            assert_eq!(count, if step == 10 { 3 } else { 2 });
        }
        let (_, _, _, count, _) = draw(vec![wheel(1.0, Modifiers::CTRL)]);
        assert_eq!(count, 13);
    }
}
