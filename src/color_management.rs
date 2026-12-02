// SPDX-License-Identifier: GPL-3.0-only

pub(super) use mengervibes::render_engine::color::{encode, luma};
use serde::{Deserialize, Serialize};

const POINTS: usize = 9;
const NEUTRAL_GAMMA: f32 = 1.0;
const D65: f32 = 6500.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum View {
    #[default]
    Standard,
    Reinhard,
    FalseColor,
}

impl View {
    const ALL: [Self; 3] = [Self::Standard, Self::Reinhard, Self::FalseColor];

    fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Reinhard => "Reinhard",
            Self::FalseColor => "False Color",
        }
    }

    fn code(self) -> u32 {
        match self {
            Self::Standard => 0,
            Self::Reinhard => 1,
            Self::FalseColor => 2,
        }
    }
}

/// Projects saved before the Blender views were removed may name a view that no longer exists
/// (for example `aces13` or `filmic`). Those load as the standard view instead of failing.
fn lenient_view<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<View>, D::Error> {
    let name = Option::<String>::deserialize(deserializer)?;
    Ok(match name.as_deref() {
        Some("reinhard") => Some(View::Reinhard),
        Some("false_color") => Some(View::FalseColor),
        _ => None,
    })
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Grade {
    #[serde(deserialize_with = "lenient_view")]
    view: Option<View>,
    gamma: Option<f32>,
    white_balance: bool,
    temperature: Option<f32>,
    tint: f32,
    reference: Option<[f32; 3]>,
    use_curves: bool,
    curves: [[f32; POINTS]; 4],
}

impl Grade {
    pub fn from_legacy(reinhard: bool) -> Self {
        Self {
            view: reinhard.then_some(View::Reinhard),
            ..Default::default()
        }
    }

    pub fn code(&self) -> f32 {
        self.view.unwrap_or_default().code() as f32
    }

    pub fn uniforms(&self) -> [f32; 40] {
        let mut data = [0.0; 40];
        data[3] = self.gamma.unwrap_or(NEUTRAL_GAMMA).clamp(0.1, 5.0) - NEUTRAL_GAMMA;
        if self.white_balance {
            let gains = self.reference.map_or_else(
                || temperature_gains(self.temperature.unwrap_or(D65), self.tint),
                neutral_gains,
            );
            for (target, gain) in data.iter_mut().zip(gains) {
                *target = gain - 1.0;
            }
        }
        if self.use_curves {
            for (point, channels) in data[4..].chunks_exact_mut(4).enumerate() {
                for (channel, value) in channels.iter_mut().enumerate() {
                    *value = self.curves[channel][point].clamp(-1.0, 1.0);
                }
            }
        }
        data
    }

    pub fn pick_reference(&mut self, reference: [f32; 3]) {
        self.reference = Some(reference);
        self.white_balance = true;
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, picking: &mut bool) {
        let mut view = self.view.unwrap_or_default();
        egui::ComboBox::from_label("View Transform")
            .selected_text(view.label())
            .show_ui(ui, |ui| {
                for entry in View::ALL {
                    ui.selectable_value(&mut view, entry, entry.label());
                }
            });
        if view != self.view.unwrap_or_default() {
            self.view = Some(view);
        }
        let mut gamma = self.gamma.unwrap_or(NEUTRAL_GAMMA);
        if super::precision_slider(ui, &mut gamma, 0.1..=5.0, "Gamma", false, false).changed() {
            self.gamma = Some(gamma);
        }
        ui.checkbox(&mut self.white_balance, "White Balance");
        if self.white_balance {
            let mut temperature = self.temperature.unwrap_or(D65);
            if super::precision_slider(
                ui,
                &mut temperature,
                2000.0..=20000.0,
                "Temperature (K)",
                false,
                false,
            )
            .changed()
            {
                self.temperature = Some(temperature);
                self.reference = None;
            }
            if super::precision_slider(ui, &mut self.tint, -100.0..=100.0, "Tint", false, false)
                .changed()
            {
                self.reference = None;
            }
            if ui
                .button(if *picking {
                    "Cancel white balance pick"
                } else {
                    "Pick neutral color"
                })
                .clicked()
            {
                *picking = !*picking;
            }
            if self.reference.is_some() && ui.button("Clear sampled white").clicked() {
                self.reference = None;
            }
        }
        ui.checkbox(&mut self.use_curves, "RGB Curves");
        if self.use_curves {
            self.curves_ui(ui);
        }
    }

    fn curves_ui(&mut self, ui: &mut egui::Ui) {
        use egui::{Color32, Pos2, Rect, Stroke, Vec2};
        let id = ui.make_persistent_id("curve_channel");
        let mut channel = ui.data(|data| data.get_temp::<usize>(id)).unwrap_or(0);
        ui.horizontal_wrapped(|ui| {
            for (index, label) in ["Combined", "Red", "Green", "Blue"].into_iter().enumerate() {
                ui.selectable_value(&mut channel, index, label);
            }
        });
        ui.data_mut(|data| data.insert_temp(id, channel));
        let (rect, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width().max(24.0), 116.0),
            egui::Sense::hover(),
        );
        let graph = rect.shrink(7.0);
        let curve = &mut self.curves[channel];
        let painter = ui.painter();
        painter.rect_filled(rect, 3.0, ui.visuals().extreme_bg_color);
        let mut points = Vec::with_capacity(POINTS);
        for (index, offset) in curve.iter_mut().enumerate() {
            let x = index as f32 / (POINTS - 1) as f32;
            let position = Pos2::new(
                egui::lerp(graph.x_range(), x),
                graph.bottom() - graph.height() * (x + *offset),
            );
            let handle = ui.interact(
                Rect::from_center_size(position, Vec2::splat(13.0)),
                id.with((channel, index)),
                egui::Sense::drag(),
            );
            if handle.dragged()
                && let Some(pointer) = handle.interact_pointer_pos()
            {
                *offset = ((graph.bottom() - pointer.y) / graph.height()).clamp(0.0, 1.0) - x;
            }
            points.push(Pos2::new(
                position.x,
                graph.bottom() - graph.height() * (x + *offset),
            ));
        }
        let color = [
            Color32::WHITE,
            Color32::LIGHT_RED,
            Color32::LIGHT_GREEN,
            Color32::LIGHT_BLUE,
        ][channel];
        painter.add(egui::Shape::line(
            points.clone(),
            Stroke::new(1.5_f32, color),
        ));
        for point in points {
            painter.circle_filled(point, 3.5, color);
        }
        if ui.button("Reset curve").clicked() {
            curve.fill(0.0);
        }
    }
}

fn neutral_gains(rgb: [f32; 3]) -> [f32; 3] {
    let average = luma(rgb).max(0.0001);
    rgb.map(|channel| (average / channel.max(0.0001)).clamp(0.125, 8.0))
}

fn temperature_gains(temperature: f32, tint: f32) -> [f32; 3] {
    let shift = 100.0 * (1.0 / temperature.clamp(2000.0, 20000.0) - 1.0 / D65);
    neutral_gains([
        (44.0 * shift).exp(),
        (-tint * 0.008).exp(),
        (-88.0 * shift).exp(),
    ])
}

#[cfg(test)]
#[test]
fn views_have_distinct_codes_and_removed_views_load_as_standard() {
    let codes: Vec<_> = View::ALL.into_iter().map(View::code).collect();
    assert_eq!(codes, vec![0, 1, 2]);
    let grade: Grade = serde_json::from_str(r#"{"view":"aces13","look":3}"#).unwrap();
    assert_eq!(grade.code(), 0.0);
    let grade: Grade = serde_json::from_str(r#"{"view":"false_color"}"#).unwrap();
    assert_eq!(grade.code(), 2.0);
    let grade: Grade = serde_json::from_str("{}").unwrap();
    assert_eq!(grade.code(), 0.0);
}
