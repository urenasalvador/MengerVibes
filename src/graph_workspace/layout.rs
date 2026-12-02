// SPDX-License-Identifier: GPL-3.0-only

use egui::{Color32, Rect, Sense, Ui, pos2};
use mengervibes::math_graph::{Area, EditorKind, Id, Layout, SplitAxis};

pub(super) enum AreaEdit {
    Split(Id, SplitAxis),
    Close(Id),
    Change(Id, EditorKind),
    Maximize(Id),
}

pub(super) fn render(
    layout: &mut Layout,
    ui: &mut Ui,
    rect: Rect,
    pane: &mut impl FnMut(&Area, &mut Ui, Rect),
) {
    match layout {
        Layout::Area(area) => pane(area, ui, rect),
        Layout::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let horizontal = *axis == SplitAxis::Horizontal;
            let min = if horizontal { rect.min.x } else { rect.min.y };
            let span = if horizontal {
                rect.width()
            } else {
                rect.height()
            };
            let gap = 6.0_f32.min(span * 0.20);
            let edge = (72.0 / span.max(1.0)).min(0.45).max(gap / span.max(1.0));
            let middle = min + span * ratio.clamp(edge, 1.0 - edge);
            let (a, separator, b) = if horizontal {
                (
                    Rect::from_min_max(rect.min, pos2(middle - gap / 2.0, rect.bottom())),
                    Rect::from_min_max(
                        pos2(middle - gap / 2.0, rect.top()),
                        pos2(middle + gap / 2.0, rect.bottom()),
                    ),
                    Rect::from_min_max(pos2(middle + gap / 2.0, rect.top()), rect.max),
                )
            } else {
                (
                    Rect::from_min_max(rect.min, pos2(rect.right(), middle - gap / 2.0)),
                    Rect::from_min_max(
                        pos2(rect.left(), middle - gap / 2.0),
                        pos2(rect.right(), middle + gap / 2.0),
                    ),
                    Rect::from_min_max(pos2(rect.left(), middle + gap / 2.0), rect.max),
                )
            };
            let response = ui
                .interact(
                    separator,
                    ui.id().with((first_id(first), first_id(second))),
                    Sense::drag(),
                )
                .on_hover_cursor(if horizontal {
                    egui::CursorIcon::ResizeHorizontal
                } else {
                    egui::CursorIcon::ResizeVertical
                });
            ui.painter().rect_filled(
                separator,
                0.0,
                if response.hovered() || response.dragged() {
                    Color32::from_rgb(70, 115, 150)
                } else {
                    Color32::from_gray(38)
                },
            );
            if response.dragged()
                && let Some(point) = response.interact_pointer_pos()
            {
                let coord = if horizontal { point.x } else { point.y };
                *ratio = ((coord - min) / span.max(1.0)).clamp(edge, 1.0 - edge);
            }
            render(first, ui, a, pane);
            render(second, ui, b, pane);
        }
    }
}

fn first_id(layout: &Layout) -> Id {
    match layout {
        Layout::Area(area) => area.id,
        Layout::Split { first, .. } => first_id(first),
    }
}

pub(super) fn find(layout: &Layout, target: Id) -> Option<&Area> {
    match layout {
        Layout::Area(area) => (area.id == target).then_some(area),
        Layout::Split { first, second, .. } => find(first, target).or_else(|| find(second, target)),
    }
}

pub(super) fn edit(layout: &mut Layout, action: &AreaEdit) -> bool {
    match layout {
        Layout::Area(area) => match *action {
            AreaEdit::Split(id, axis) if area.id == id => {
                let mut other = Area::new(if area.editor == EditorKind::Viewport {
                    EditorKind::NodeEditor
                } else {
                    area.editor
                });
                other.node_view = area.node_view.clone();
                *layout = Layout::Split {
                    axis,
                    ratio: 0.5,
                    first: Box::new(Layout::Area(area.clone())),
                    second: Box::new(Layout::Area(other)),
                };
                true
            }
            AreaEdit::Change(id, editor) if area.id == id => {
                area.editor = editor;
                true
            }
            _ => false,
        },
        Layout::Split { first, second, .. } => {
            if let AreaEdit::Close(id) = *action {
                if matches!(&**first, Layout::Area(area) if area.id == id) {
                    *layout = (**second).clone();
                    return true;
                }
                if matches!(&**second, Layout::Area(area) if area.id == id) {
                    *layout = (**first).clone();
                    return true;
                }
            }
            edit(first, action) || edit(second, action)
        }
    }
}

pub(super) fn uses_viewport(layout: &Layout) -> bool {
    match layout {
        Layout::Area(area) => area.editor == EditorKind::Viewport,
        Layout::Split { first, second, .. } => uses_viewport(first) || uses_viewport(second),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_join_keep_the_sibling_and_independent_area_ids() {
        let area = Area::new(EditorKind::NodeEditor);
        let id = area.id;
        let mut layout = Layout::Area(area);
        assert!(edit(
            &mut layout,
            &AreaEdit::Split(id, SplitAxis::Horizontal)
        ));
        let Layout::Split { first, second, .. } = &layout else {
            panic!()
        };
        assert_eq!(first_id(first), id);
        let sibling = first_id(second);
        assert_ne!(id, sibling);
        assert!(edit(
            &mut layout,
            &AreaEdit::Change(sibling, EditorKind::Evaluation)
        ));
        assert!(edit(&mut layout, &AreaEdit::Close(id)));
        assert_eq!(
            find(&layout, sibling).unwrap().editor,
            EditorKind::Evaluation
        );
        assert!(!edit(&mut layout, &AreaEdit::Close(sibling)));
    }
}
