// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::BTreeMap, sync::Arc};

use mengervibes::math_graph::{Id, Layout, NodeTree, NodeView, Project};
use serde::{Deserialize, Serialize};

use super::scene;

/// What a path chosen in the program's own file dialog is for.
pub(crate) enum FileTask {
    OpenProject,
    ImportOldProject,
    /// `exit`: "Save and close", so the program exits once the project is saved.
    SaveProject { exit: bool },
    ExportPreset(Id),
    ImportPreset,
    /// The HDRI texture field with this egui id loads the chosen panorama on the next frame.
    Hdri(egui::Id),
}

pub(super) enum ItemAction {
    Rename { name: String, focus: bool },
    Delete,
}

pub(crate) type WorkspaceLayouts = Arc<BTreeMap<Id, Layout>>;

#[derive(Clone, PartialEq)]
pub(crate) struct InitialTree {
    pub(super) tree: Arc<NodeTree>,
    pub(super) positions: BTreeMap<Id, [f32; 2]>,
    pub(super) interfaces: [Option<[f32; 2]>; 2],
}

pub(crate) type InitialTrees = Arc<BTreeMap<Id, InitialTree>>;

#[derive(Serialize, Deserialize)]
pub(super) struct SavedProjectSettings<Editors> {
    pub(super) output: crate::OutputSettings,
    pub(super) pixel_sampling: crate::pixel_sampling::PixelSampling,
    pub(super) adaptive_resolution: bool,
    pub(super) navigation_budget_ms: u32,
    pub(super) show_render_frame: bool,
    pub(super) hdr_path_field: String,
    #[serde(default)]
    pub(super) preset_import_path: String,
    pub(super) maximized: Option<Id>,
    pub(super) selected_node: Option<(Id, Id)>,
    pub(super) evaluation: Editors,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) scene_graph: Option<scene::SceneGraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) preset_view_camera: Option<bool>,
}

pub(super) struct SavedState {
    pub(super) project: Arc<Project>,
    pub(super) active_tree: Option<Id>,
    pub(super) views: BTreeMap<Id, NodeView>,
    pub(super) scene: [f32; crate::PRESET_VALUE_COUNT],
    pub(super) options: serde_json::Value,
    pub(super) hdri: Option<Arc<[u8]>>,
}
