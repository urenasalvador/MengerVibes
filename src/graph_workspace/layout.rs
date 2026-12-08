// SPDX-License-Identifier: GPL-3.0-only

use egui::{Color32, Rect, Sense, Ui, pos2};
use std::collections::BTreeMap;

use mengervibes::math_graph::{Area, EditorKind, Id, Layout, NodeView, SplitAxis};

use super::evaluation;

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
            // Join with sibling: the area the command comes from takes the space of its sibling.
            // A sibling split into several areas is left alone, so they are not lost at once.
            if let AreaEdit::Close(id) = *action {
                let is = |layout: &Layout| matches!(layout, Layout::Area(area) if area.id == id);
                let single = |layout: &Layout| matches!(layout, Layout::Area(_));
                if is(first) || is(second) {
                    if !(single(first) && single(second)) {
                        return false;
                    }
                    *layout = if is(first) { (**first).clone() } else { (**second).clone() };
                    return true;
                }
            }
            edit(first, action) || edit(second, action)
        }
    }
}

/// Whether the area can join with its sibling: true when the sibling is a single area, false
/// when it is split into several, None when the area has no sibling.
pub(super) fn can_join(layout: &Layout, target: Id) -> Option<bool> {
    match layout {
        Layout::Area(_) => None,
        Layout::Split { first, second, .. } => {
            let is = |layout: &Layout| matches!(layout, Layout::Area(area) if area.id == target);
            if is(first) {
                Some(matches!(&**second, Layout::Area(_)))
            } else if is(second) {
                Some(matches!(&**first, Layout::Area(_)))
            } else {
                can_join(first, target).or_else(|| can_join(second, target))
            }
        }
    }
}

/// `can_join` for every area of the layout.
pub(super) fn join_states(layout: &Layout) -> Vec<(Id, Option<bool>)> {
    fn walk(node: &Layout, root: &Layout, out: &mut Vec<(Id, Option<bool>)>) {
        match node {
            Layout::Area(area) => out.push((area.id, can_join(root, area.id))),
            Layout::Split { first, second, .. } => {
                walk(first, root, out);
                walk(second, root, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(layout, layout, &mut out);
    out
}

pub(super) fn uses_viewport(layout: &Layout) -> bool {
    match layout {
        Layout::Area(area) => area.editor == EditorKind::Viewport,
        Layout::Split { first, second, .. } => uses_viewport(first) || uses_viewport(second),
    }
}

pub(super) fn editor_label(editor: EditorKind) -> &'static str {
    match editor {
        EditorKind::Viewport => "Viewport",
        EditorKind::NodeEditor => "Nodes",
        EditorKind::Properties => "Properties",
        EditorKind::Evaluation => "Evaluation",
        EditorKind::Presets => "Presets",
        EditorKind::Performance => "Performance",
    }
}

pub(super) fn explore_layout() -> Layout {
    Layout::Split {
        axis: SplitAxis::Horizontal,
        ratio: 0.70,
        first: Box::new(Layout::Split {
            axis: SplitAxis::Vertical,
            ratio: 0.57,
            first: Box::new(Layout::Area(Area::new(EditorKind::Viewport))),
            second: Box::new(Layout::Area(Area::new(EditorKind::NodeEditor))),
        }),
        second: Box::new(Layout::Area(Area::new(EditorKind::Properties))),
    }
}

/// Copies `layout` giving every area a new id. Live node views and evaluation panels are copied
/// under the new ids; an area without a live view keeps the view saved in the layout.
pub(super) fn copy_layout(
    layout: &Layout,
    views: &BTreeMap<Id, NodeView>,
    editors: &BTreeMap<Id, evaluation::Panel>,
    copied_views: &mut BTreeMap<Id, NodeView>,
    copied_editors: &mut BTreeMap<Id, evaluation::Panel>,
) -> Layout {
    match layout {
        Layout::Area(area) => {
            let mut copy = Area::new(area.editor);
            copy.node_view = views.get(&area.id).cloned().or_else(|| area.node_view.clone());
            if let Some(view) = views.get(&area.id) {
                copied_views.insert(copy.id, view.clone());
            }
            let panel = editors.get(&area.id).and_then(|panel| {
                serde_json::from_value::<evaluation::Panel>(serde_json::to_value(panel).ok()?).ok()
            });
            if let Some(panel) = panel {
                copied_editors.insert(copy.id, panel);
            }
            Layout::Area(copy)
        }
        Layout::Split { axis, ratio, first, second } => Layout::Split {
            axis: *axis,
            ratio: *ratio,
            first: Box::new(copy_layout(first, views, editors, copied_views, copied_editors)),
            second: Box::new(copy_layout(second, views, editors, copied_views, copied_editors)),
        },
    }
}

pub(super) fn math_layout() -> Layout {
    Layout::Split {
        axis: SplitAxis::Horizontal,
        ratio: 0.44,
        first: Box::new(Layout::Area(Area::new(EditorKind::Viewport))),
        second: Box::new(Layout::Split {
            axis: SplitAxis::Vertical,
            ratio: 0.69,
            first: Box::new(Layout::Area(Area::new(EditorKind::NodeEditor))),
            second: Box::new(Layout::Area(Area::new(EditorKind::Evaluation))),
        }),
    }
}
