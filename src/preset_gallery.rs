// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::BTreeMap, sync::Arc};

use mengervibes::math_graph::Id;

const MIN_CARD_WIDTH: f32 = 64.0;
const CARD_GAP: f32 = 8.0;
const DEFAULT_CARD_WIDTH: f32 = 164.0;
const CARD_SCROLL_ID: &str = "preset_cards";

pub enum Action {
    Add,
    Load(Id),
    Update(Id),
    Remove(Id),
    Rename(Id, String),
    /// Writes the preset as a standalone `.mvpreset` file.
    Export(Id),
}

/// One preset of the open project as the gallery shows it.
pub struct Card {
    pub id: Id,
    pub name: String,
    /// The preview resource id and its PNG bytes.
    pub preview: Option<(Id, Arc<[u8]>)>,
}

/// The preset cards of the open project. It only draws them and reports what was clicked; the
/// project holds the presets.
pub struct Gallery {
    card_width: f32,
    editing_name: Option<(Id, String)>,
    confirming_removal: Option<Id>,
    scroll_to_end: bool,
    visible_cards: std::ops::Range<usize>,
    /// Decoded previews of the visible cards, with the resource each one came from.
    thumbnails: BTreeMap<Id, (Id, Option<egui::TextureHandle>)>,
}

impl Default for Gallery {
    fn default() -> Self {
        Self {
            card_width: DEFAULT_CARD_WIDTH,
            editing_name: None,
            confirming_removal: None,
            scroll_to_end: false,
            visible_cards: 0..0,
            thumbnails: BTreeMap::new(),
        }
    }
}

impl Gallery {
    /// Decoded previews are kept only for the cards in view.
    fn keep_previews(&mut self, visible: std::ops::Range<usize>, cards: &[Card]) {
        let shown: Vec<Id> = cards[visible.clone()].iter().map(|card| card.id).collect();
        self.thumbnails.retain(|id, _| shown.contains(id));
        self.visible_cards = visible;
    }

    /// Scrolls to the newest card on the next frame.
    pub fn show_last(&mut self) {
        self.scroll_to_end = true;
    }

    pub fn hide(&mut self) {
        self.thumbnails.clear();
        self.visible_cards = 0..0;
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, status: &str, cards: &[Card]) -> Option<Action> {
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if ui.button("+ Add preset").on_hover_text("Save the current view as a new preset").clicked() {
                action = Some(Action::Add);
            }
        });

        // Reserve the scrollbar's width even during its first frame.
        ui.spacing_mut().scroll.floating = false;
        let scrollbar_width = ui.spacing().scroll.allocated_width();
        let max_width = (ui.available_width() - scrollbar_width).floor().max(1.0);
        let mut card_width = self.card_width.min(max_width);
        ui.horizontal_wrapped(|ui| {
            ui.label("Card width");
            ui.spacing_mut().slider_width = 76.0;
            let width = crate::numeric_wheel::slider(
                ui, &mut card_width, MIN_CARD_WIDTH.min(max_width)..=max_width, 1.0, "",
                |slider| slider.step_by(1.0).suffix(" px"),
            );
            if width.changed() {
                self.card_width = card_width;
            }
        });

        if let Some(id) = self.confirming_removal {
            ui.horizontal_wrapped(|ui| {
                ui.label("Remove preset?");
                if ui.small_button("Remove").clicked() {
                    action = Some(Action::Remove(id));
                    self.confirming_removal = None;
                }
                if ui.small_button("Cancel").clicked() {
                    self.confirming_removal = None;
                }
            });
        } else if let Some((id, text)) = &mut self.editing_name {
            let mut finish_rename = false;
            ui.horizontal_wrapped(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(text)
                        .desired_width((ui.available_width() - 55.0).max(40.0).min(ui.available_width()))
                        .char_limit(80),
                );
                if ui.small_button("OK").clicked()
                    || (edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)))
                {
                    action = Some(Action::Rename(*id, std::mem::take(text)));
                    finish_rename = true;
                } else if ui
                    .small_button("×")
                    .on_hover_text("Cancel rename")
                    .clicked()
                    || ui.input(|input| input.key_pressed(egui::Key::Escape))
                {
                    finish_rename = true;
                }
            });
            if finish_rename {
                self.editing_name = None;
            }
        }

        if !status.is_empty() {
            ui.add(egui::Label::new(egui::RichText::new(status).small()).truncate())
                .on_hover_text(status);
        }
        ui.separator();

        if cards.is_empty() {
            ui.weak("No presets yet");
            return action;
        }

        let columns = ((max_width + CARD_GAP) / (card_width + CARD_GAP))
            .floor()
            .max(1.0) as usize;
        let rows = cards.len().div_ceil(columns);
        let thumbnail_height = card_width * 0.6;
        let card_size = egui::vec2(card_width, thumbnail_height + 26.0);
        let row_stride = card_size.y + CARD_GAP;
        let content_height = row_stride * rows as f32 - CARD_GAP;
        let max_offset = (content_height - ui.available_height()).max(0.0);
        let scroll_id = ui.make_persistent_id(egui::Id::new(CARD_SCROLL_ID));
        let offset =
            egui::scroll_area::State::load(ui.ctx(), scroll_id).map_or(0.0, |state| state.offset.y);
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt(CARD_SCROLL_ID)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_end) || offset > max_offset {
            scroll = scroll.vertical_scroll_offset(max_offset);
        }
        scroll.show_viewport(ui, |ui, viewport| {
            ui.set_min_height(content_height);
            let first_row = (viewport.min.y / row_stride).floor().max(0.0) as usize;
            let last_row = ((viewport.max.y / row_stride).ceil().max(0.0) as usize + 1).min(rows);
            let end = (last_row * columns).min(cards.len());
            let visible = (first_row * columns).min(end)..end;
            self.keep_previews(visible.clone(), cards);
            let origin = ui.max_rect().min;
            for index in visible {
                let offset = egui::vec2(
                    (index % columns) as f32 * (card_width + CARD_GAP),
                    (index / columns) as f32 * row_stride,
                );
                let rect = egui::Rect::from_min_size(origin + offset, card_size);
                let id = cards[index].id;
                ui.scope_builder(egui::UiBuilder::new().id_salt(id).max_rect(rect), |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(rect));
                    if let Some(card_action) = self.card_ui(ui, &cards[index], card_width, thumbnail_height)
                    {
                        action = Some(card_action);
                    }
                });
            }
        });
        action
    }

    fn card_ui(
        &mut self,
        ui: &mut egui::Ui,
        card: &Card,
        width: f32,
        height: f32,
    ) -> Option<Action> {
        let id = card.id;
        // Decode the preview once per resource; a preview that does not decode is not retried.
        if let Some((resource, bytes)) = &card.preview {
            let current = self.thumbnails.get(&id).is_some_and(|(loaded, _)| loaded == resource);
            if !current {
                let texture = image::load_from_memory(bytes).ok().map(|image| {
                    let pixels = image.to_rgba8();
                    let color = egui::ColorImage::from_rgba_unmultiplied(
                        [pixels.width() as usize, pixels.height() as usize],
                        pixels.as_raw(),
                    );
                    ui.ctx().load_texture(format!("preset_{id}"), color, egui::TextureOptions::LINEAR)
                });
                self.thumbnails.insert(id, (*resource, texture));
            }
        } else {
            self.thumbnails.remove(&id);
        }
        let texture = self.thumbnails.get(&id).and_then(|(_, texture)| texture.clone());
        let name = if card.name.is_empty() {
            "Untitled preset".to_owned()
        } else {
            card.name.clone()
        };
        let size = egui::vec2(width, height);
        let (rect, preview) = ui.allocate_exact_size(size, egui::Sense::click());
        let style = *ui.style().interact(&preview);
        ui.painter().rect_filled(rect, 4.0, style.weak_bg_fill);
        if let Some(texture) = &texture {
            let scale = (width / texture.size_vec2().x).min(height / texture.size_vec2().y);
            let fit = egui::Rect::from_center_size(rect.center(), scale * texture.size_vec2());
            ui.painter().image(
                texture.id(),
                fit,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "No preview",
                egui::TextStyle::Small.resolve(ui.style()),
                ui.visuals().weak_text_color(),
            );
        }
        ui.painter()
            .rect_stroke(rect, 4.0, style.bg_stroke, egui::StrokeKind::Inside);
        let mut action = preview
            .on_hover_text(format!("Load {name}"))
            .clicked()
            .then_some(Action::Load(id));
        ui.allocate_ui_with_layout(
            egui::vec2(width, 0.0),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                ui.menu_button("⋯", |ui| {
                    if ui.button("Load").clicked() {
                        action = Some(Action::Load(id));
                        ui.close_menu();
                    }
                    if ui.button("Rename").clicked() {
                        self.confirming_removal = None;
                        self.editing_name = Some((id, name.clone()));
                        ui.close_menu();
                    }
                    if ui.button("Update from current view").clicked() {
                        action = Some(Action::Update(id));
                        ui.close_menu();
                    }
                    if ui.button("Export…").clicked() {
                        action = Some(Action::Export(id));
                        ui.close_menu();
                    }
                    if ui.button("Remove…").clicked() {
                        self.editing_name = None;
                        self.confirming_removal = Some(id);
                        ui.close_menu();
                    }
                });
                ui.add(egui::Label::new(&name).truncate())
                    .on_hover_text(&name);
            },
        );
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_fit_the_panel_and_only_the_visible_ones_are_prepared() {
        let mut gallery = Gallery::default();
        let cards: Vec<Card> = (1..=35_u128)
            .map(|number| Card { id: Id::from_u128(number), name: format!("view {number}"), preview: None })
            .collect();
        let ctx = egui::Context::default();
        let render = |gallery: &mut Gallery, panel_width: f32| {
            let mut panel_right = 0.0;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 450.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::SidePanel::left("test_presets")
                        .exact_width(panel_width)
                        .show(ctx, |ui| {
                            gallery.ui(ui, "", &cards);
                        });
                    panel_right = ctx.available_rect().left();
                },
            );
            assert!(
                (panel_right - panel_width).abs() <= 1.0,
                "Panel grew to {panel_right}"
            );
            output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect)
                        if rect.rect.width() > 0.0
                            && (rect.rect.height() / rect.rect.width() - 0.6).abs() < 0.01 =>
                    {
                        assert!(
                            rect.rect.right() <= panel_right,
                            "Card overflowed the left panel"
                        );
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        gallery.card_width = 238.0;
        let wide_cards = render(&mut gallery, 240.0);
        assert!(!wide_cards.is_empty());
        assert!(
            wide_cards
                .iter()
                .all(|card| card.width() > 188.0 && card.width() <= 240.0)
        );
        assert!(!gallery.visible_cards.is_empty());
        assert!(gallery.visible_cards.end < cards.len());
        assert!(gallery.visible_cards.len() < 10);

        gallery.card_width = MIN_CARD_WIDTH;
        let small_cards = render(&mut gallery, 240.0);
        assert!(
            small_cards
                .iter()
                .all(|card| (card.width() - MIN_CARD_WIDTH).abs() < 1.0)
        );
        assert!(
            small_cards
                .iter()
                .any(|card| card.left() > small_cards[0].left()),
            "Expected multiple columns"
        );
        assert!(
            small_cards
                .iter()
                .any(|card| card.top() != small_cards[0].top()),
            "Expected multiple rows"
        );

        gallery.card_width = 500.0;
        let resized_cards = render(&mut gallery, 360.0);
        assert!(
            resized_cards
                .iter()
                .all(|card| card.width() > 300.0 && card.width() <= 360.0)
        );
        assert!(!resized_cards.is_empty());
        assert_eq!(gallery.card_width, 500.0);
    }
}
