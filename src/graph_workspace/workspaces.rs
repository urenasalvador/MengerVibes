// SPDX-License-Identifier: GPL-3.0-only

use super::*;

impl GraphWorkspace {
    pub(super) fn workspace_menu(&mut self, ui: &mut Ui) {
        let choices: Vec<_> = self
            .project()
            .workspaces()
            .values()
            .map(|work| (work.id, work.name.clone()))
            .collect();
        let active = self.project().active_workspace();
        ui.menu_button(
            choices
                .iter()
                .find(|(id, _)| Some(*id) == active)
                .map_or("Workspaces", |(_, name)| name.as_str()),
            |ui| {
                for (id, name) in &choices {
                    if ui.selectable_label(Some(*id) == active, name).clicked() {
                        if Some(*id) != active {
                            self.maximized = None;
                            self.pick_area = None;
                            self.node_drag = None;
                            self.apply([Edit::SetActiveWorkspace(*id)]);
                        }
                        ui.close_menu();
                    }
                }
                ui.separator();
                if ui.button("Add workspace").clicked() {
                    self.new_workspace();
                    ui.close_menu();
                }
                if let Some((id, name)) = choices.iter().find(|(id, _)| Some(*id) == active) {
                    if ui.button("Reset workspace").clicked() {
                        self.reset_workspace(*id);
                        ui.close_menu();
                    }
                    if ui.button("Rename workspace…").clicked() {
                        self.workspace_dialog = Some((
                            *id,
                            ItemAction::Rename {
                                name: name.clone(),
                                focus: true,
                            },
                        ));
                        ui.close_menu();
                    }
                    if ui.button("Delete workspace…").clicked() {
                        self.workspace_dialog = Some((*id, ItemAction::Delete));
                        ui.close_menu();
                    }
                }
            },
        );
    }

    pub(super) fn new_workspace(&mut self) {
        let workspaces = self.project().workspaces();
        let name = (workspaces.len() + 1..)
            .map(|number| format!("Math {number}"))
            .find(|name| workspaces.values().all(|workspace| workspace.name != *name))
            .expect("available workspace name");
        // The new workspace is a copy of the active one as it is now (its areas with their current
        // views and evaluation panels, each under a new id); without an active workspace it is
        // the default Math layout.
        let mut copied_views = BTreeMap::new();
        let mut copied_editors = BTreeMap::new();
        let layout = match self.project().active_workspace().and_then(|active| self.project().workspaces().get(&active)) {
            Some(active) => copy_layout(&active.layout, &self.views, &self.editors, &mut copied_views, &mut copied_editors),
            None => math_layout(),
        };
        let workspace = Workspace {
            id: Id::new_v4(),
            name,
            layout,
        };
        let id = workspace.id;
        let initial_layout = workspace.layout.clone();
        if self.apply([Edit::PutWorkspace(workspace), Edit::SetActiveWorkspace(id)]) {
            Arc::make_mut(&mut self.initial_layouts).insert(id, initial_layout);
            self.views.extend(copied_views);
            self.editors.extend(copied_editors);
            self.maximized = None;
            self.pick_area = None;
            self.node_drag = None;
        }
    }

    pub(super) fn reset_workspace(&mut self, id: Id) {
        let (Some(mut workspace), Some(initial_layout)) = (
            self.project().workspaces().get(&id).cloned(),
            self.initial_layouts.get(&id).cloned(),
        ) else {
            return;
        };
        let previous = std::mem::replace(&mut workspace.layout, initial_layout.clone());
        if previous == initial_layout || self.apply([Edit::PutWorkspace(workspace)]) {
            let other_area = |area: &Id| {
                layout::find(&previous, *area).is_none()
                    && layout::find(&initial_layout, *area).is_none()
            };
            self.views.retain(|area, _| other_area(area));
            self.links.retain(|area, _| other_area(area));
            self.maximized = None;
            self.pick_area = None;
            self.pick_uv = None;
            self.node_drag = None;
        }
    }

    pub(super) fn show_workspace_dialog(&mut self, ctx: &egui::Context) {
        let Some((id, mut action)) = self.workspace_dialog.take() else {
            return;
        };
        let Some(workspace) = self.project().workspaces().get(&id) else {
            return;
        };
        let prompt = format!("Delete {:?} and its area layout?", workspace.name);
        match Self::show_item_dialog(ctx, "workspace", &mut action, &prompt) {
            Some(true) => match action {
                ItemAction::Rename { name, .. } if name.trim() != workspace.name => {
                    let mut workspace = workspace.clone();
                    workspace.name = name.trim().to_owned();
                    self.apply([Edit::PutWorkspace(workspace)]);
                }
                ItemAction::Delete => self.delete_workspace(id),
                ItemAction::Rename { .. } => {}
            },
            None => self.workspace_dialog = Some((id, action)),
            Some(false) => {}
        }
    }

    fn show_item_dialog(
        ctx: &egui::Context,
        item: &str,
        action: &mut ItemAction,
        delete_prompt: &str,
    ) -> Option<bool> {
        let dialog = egui::Modal::new(egui::Id::new(("edit_item", item))).show(ctx, |ui| {
            let mut enter = false;
            let (button, enabled) = match action {
                ItemAction::Rename { name, focus } => {
                    ui.heading(format!("Rename {item}"));
                    let field = ui.text_edit_singleline(name);
                    if std::mem::take(focus) {
                        field.request_focus();
                    }
                    enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    ("Rename", !name.trim().is_empty())
                }
                ItemAction::Delete => {
                    ui.heading(format!("Delete {item}"));
                    ui.label(delete_prompt);
                    ("Delete", true)
                }
            };
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel").clicked();
                let confirm = ui.add_enabled(enabled, egui::Button::new(button)).clicked();
                (cancel, confirm || enabled && enter)
            })
            .inner
        });
        let (cancel, confirm) = dialog.inner;
        if confirm {
            Some(true)
        } else if cancel || dialog.should_close() {
            Some(false)
        } else {
            None
        }
    }

    pub(super) fn show_tree_dialog(&mut self, ctx: &egui::Context) {
        let Some((id, mut action)) = self.tree_dialog.take() else {
            return;
        };
        let Some(tree) = self.project().trees().get(&id).cloned() else {
            return;
        };
        let prompt = format!("Delete {:?} from this project?", tree.name);
        match Self::show_item_dialog(ctx, "tree", &mut action, &prompt) {
            Some(true) => match action {
                ItemAction::Rename { name, .. } if name.trim() != tree.name => {
                    let mut tree = (*tree).clone();
                    tree.name = name.trim().to_owned();
                    self.apply([Edit::PutTree(tree)]);
                }
                ItemAction::Delete => self.delete_tree(id),
                ItemAction::Rename { .. } => {}
            },
            None => self.tree_dialog = Some((id, action)),
            Some(false) => {}
        }
    }

    pub(super) fn reset_tree(&mut self, id: Id) {
        let (Some(initial), Some(current)) = (self.initial_trees.get(&id), self.project().trees().get(&id)) else {
            return;
        };
        let mut tree = (*initial.tree).clone();
        tree.name.clone_from(&current.name);
        let clear_render = self.project().render_tree() == Some(id)
            && !matches!(tree.contract, mengervibes::math_graph::OutputContract::DistanceField { .. });
        let positions = initial.positions.iter().map(|(&node, &position)| {
            Edit::SetNodePosition { tree: id, node, position }
        });
        let edits = [Edit::PutTree(tree), Edit::ClearNodePositions(id)]
            .into_iter()
            .chain(positions)
            .chain([false, true].into_iter().zip(initial.interfaces).filter_map(|(output, position)| {
                position.map(|position| Edit::SetInterfacePosition { tree: id, output, position })
            }))
            .chain(clear_render.then_some(Edit::SelectRenderTree(None)))
            .collect::<Vec<_>>();
        if self.apply(edits) {
        self.links.retain(|_, drag| drag.tree != id);
            self.selected_node = self.selected_node.filter(|(tree, _)| *tree != id);
            self.node_drag = None;
        }
    }

    fn delete_tree(&mut self, id: Id) {
        if let Some(owner) = self.project().trees().values().find(|tree| {
            tree.id != id && tree.nodes.iter().any(|node| canvas::subgroup(&node.kind) == Some(id))
        }) {
            self.status = format!("Cannot delete this tree while {:?} uses it.", owner.name);
            return;
        }
        let replace_default = self.scene.as_ref().and_then(scene::SceneGraph::default_field) == Some(id);
        let mut edits = vec![Edit::RemoveTree(id)];
        let replacement = if replace_default {
            let trees = canvas::FractalTemplate::legacy_definition(
                crate::Fractal::Menger, &crate::App::default(), None,
            );
            let root = trees[0].id;
            edits.extend(trees.into_iter().flat_map(canvas::study_tree_edits));
            Some(root)
        } else {
            None
        };
        if self.apply(edits) {
            if let Some(graph) = &mut self.scene {
                graph.remap_field(id, None);
                if let Some(field) = replacement {
                    graph.set_default_field(field);
                }
            }
            self.sync_scene_field();
            for layout in Arc::make_mut(&mut self.initial_layouts).values_mut() {
                layout.forget_tree(id);
            }
            if self.active_tree == Some(id) {
                self.active_tree = self.project().render_tree()
                    .or_else(|| self.project().trees().keys().next().copied());
            }
            for view in self.views.values_mut().filter(|view| view.pinned_tree == Some(id)) {
                view.pinned_tree = None;
                view.group_path.clear();
                view.selection.clear();
            }
            self.editors.retain(|_, panel| panel.tree != Some(id));
            self.links.retain(|_, drag| drag.tree != id);
            self.selected_node = self.selected_node.filter(|(tree, _)| *tree != id);
            self.node_drag = None;
        }
    }

    fn delete_workspace(&mut self, id: Id) {
        let deleted = self.project().workspaces()[&id].layout.clone();
        if self.apply([Edit::RemoveWorkspace(id)]) {
            Arc::make_mut(&mut self.initial_layouts).remove(&id);
            self.maximized = None;
            self.pick_area = None;
            self.node_drag = None;
            self.links.retain(|area, _| layout::find(&deleted, *area).is_none());
            self.editors.retain(|area, _| layout::find(&deleted, *area).is_none());
        }
    }
}
