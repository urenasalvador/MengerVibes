// SPDX-License-Identifier: GPL-3.0-only

use super::{Diagnostic, MathType, Precision, catalog::*, model::*, storage, validate_trees};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    io,
    path::Path,
    sync::Arc,
};

const HISTORY_LIMIT: usize = 128;
const MAX_LAYOUT_DEPTH: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("graph has {} structural diagnostics", .0.len())]
    InvalidGraph(Vec<Diagnostic>),
    #[error("tree {0} is immutable")]
    ReadOnlyTree(Id),
    #[error("tree {0} was not found")]
    MissingTree(Id),
    #[error("a different definition already uses tree ID {0}")]
    TreeCollision(Id),
    #[error("node {node} in tree {tree} must reference a group or an iteration body")]
    NotAGroup { tree: Id, node: Id },
    #[error("expected revision {expected}, found {current}")]
    Conflict { expected: u64, current: u64 },
    #[error("revision counter exhausted")]
    RevisionOverflow,
    #[error("unsupported {kind} format version {version}")]
    UnsupportedVersion { kind: &'static str, version: u32 },
    #[error("{0}")]
    InvalidDocument(&'static str),
    #[error("invalid legacy preset: {0}")]
    InvalidPreset(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub(crate) id: Id,
    pub(crate) name: String,
    pub(crate) trees: TreeSet,
    pub(crate) graph_positions: BTreeMap<Id, BTreeMap<Id, [f32; 2]>>,
    pub(crate) interface_positions: BTreeMap<Id, [Option<[f32; 2]>; 2]>,
    pub(crate) presets: BTreeMap<Id, ProjectPreset>,
    pub(crate) resources: BTreeMap<Id, Resource>,
    pub(crate) workspaces: BTreeMap<Id, Workspace>,
    pub(crate) active_workspace: Option<Id>,
    pub(crate) render_tree: Option<Id>,
    pub(crate) editor_tree: Option<Id>,
    // Reuse the existing preset encoding for the built-in formula and its mutations.
    pub(crate) formula_preset: Option<Vec<f32>>,
    pub(crate) scene: Option<ProjectScene>,
}

impl Project {
    pub fn new(name: impl Into<String>) -> Self {
        let workspace = Workspace {
            id: Id::new_v4(),
            name: "Explore".into(),
            layout: Layout::Area(Area::new(EditorKind::Viewport)),
        };
        Self {
            id: Id::new_v4(),
            name: name.into(),
            trees: TreeSet::new(),
            graph_positions: BTreeMap::new(),
            interface_positions: BTreeMap::new(),
            presets: BTreeMap::new(),
            resources: BTreeMap::new(),
            active_workspace: Some(workspace.id),
            workspaces: [(workspace.id, workspace)].into(),
            render_tree: None,
            editor_tree: None,
            formula_preset: None,
            scene: None,
        }
    }

    pub fn id(&self) -> Id {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn trees(&self) -> &TreeSet {
        &self.trees
    }
    pub fn node_position(&self, tree: Id, node: Id) -> Option<[f32; 2]> {
        self.graph_positions.get(&tree)?.get(&node).copied()
    }

    pub fn interface_position(&self, tree: Id, output: bool) -> Option<[f32; 2]> {
        self.interface_positions.get(&tree)?[usize::from(output)]
    }

    pub fn with_area_views(&self, views: &BTreeMap<Id, NodeView>) -> Self {
        fn update(layout: &mut Layout, views: &BTreeMap<Id, NodeView>) {
            match layout {
                Layout::Area(area) => {
                    if let Some(view) = views.get(&area.id) {
                        area.node_view = Some(view.clone());
                    }
                }
                Layout::Split { first, second, .. } => {
                    update(first, views);
                    update(second, views);
                }
            }
        }
        let mut project = self.clone();
        for workspace in project.workspaces.values_mut() {
            update(&mut workspace.layout, views);
        }
        project
    }
    pub fn with_workspace_layout_from(mut self, source: &Self) -> Self {
        self.workspaces.clone_from(&source.workspaces);
        self.active_workspace = source.active_workspace;
        self
    }
    pub fn presets(&self) -> &BTreeMap<Id, ProjectPreset> {
        &self.presets
    }
    pub fn resources(&self) -> &BTreeMap<Id, Resource> {
        &self.resources
    }
    pub fn workspaces(&self) -> &BTreeMap<Id, Workspace> {
        &self.workspaces
    }
    pub fn active_workspace(&self) -> Option<Id> {
        self.active_workspace
    }
    pub fn render_tree(&self) -> Option<Id> {
        self.render_tree
    }

    pub fn editor_tree(&self) -> Option<Id> {
        self.editor_tree
    }

    pub fn formula_preset(&self) -> Option<&[f32]> {
        self.formula_preset.as_deref()
    }

    pub fn with_formula_state(mut self, editor_tree: Option<Id>, preset: Vec<f32>) -> Self {
        self.editor_tree = editor_tree.filter(|id| self.trees.contains_key(id));
        self.formula_preset = Some(preset);
        for workspace in self.workspaces.values_mut() {
            workspace.layout.clean_node_views(&self.trees, self.editor_tree);
        }
        self
    }

    pub fn scene(&self) -> Option<&ProjectScene> {
        self.scene.as_ref()
    }

    pub fn with_scene(mut self, options: serde_json::Value, hdri: Option<Arc<[u8]>>) -> Self {
        if let Some(ProjectScene { environment: Environment::Embedded { resource }, .. }) = self.scene
            && !self.presets.values().flat_map(preset_resources).any(|id| id == resource)
        {
            self.resources.remove(&resource);
        }
        let environment = if let Some(bytes) = hdri {
            let resource = Id::new_v4();
            self.resources.insert(resource, Resource { kind: ResourceKind::RadianceHdr, bytes });
            Environment::Embedded { resource }
        } else {
            Environment::Uniform
        };
        self.scene = Some(ProjectScene { options, environment });
        self
    }

    /// The trees reachable from `root` through live nodes, with dead nodes
    /// removed, ready to lower for rendering.
    pub fn render_trees(&self, root: Id) -> TreeSet {
        let mut out = TreeSet::new();
        let mut pending = vec![root];
        while let Some(id) = pending.pop() {
            if out.contains_key(&id) {
                continue;
            }
            let Some(tree) = self.trees.get(&id) else { continue };
            pending.extend(tree.live_dependencies());
            let kept = tree
                .without_dead_nodes()
                .map_or_else(|| Arc::clone(tree), Arc::new);
            out.insert(id, kept);
        }
        out
    }

    pub fn has_same_render_graph(&self, other: &Self) -> bool {
        self.compare_render_graph(other, |_, _| false)
    }

    pub fn has_same_render_structure(&self, other: &Self) -> bool {
        self.compare_render_graph(other, |left, right| {
            let (left, right) = (live_part(left), live_part(right));
            let (left, right) = (&*left, &*right);
            left.schema_version == right.schema_version
                && left.interface == right.interface
                && left.nodes == right.nodes
                && left.links == right.links
                && left.input_defaults.keys().eq(right.input_defaults.keys())
                && left.interface.inputs.iter().all(|port| {
                    live_input(&port.shape)
                        || same_json(left.input_defaults.get(&port.id), right.input_defaults.get(&port.id))
                })
                && left.nodes.iter().all(|node| {
                    let a = left.input_values.get(&node.id);
                    let b = right.input_values.get(&node.id);
                    let target = node.kind.referenced_tree();
                    let children = target.and_then(|id| self.trees.get(&id).zip(other.trees.get(&id)));
                    a.into_iter().chain(b).flat_map(|values| values.keys()).all(|port| {
                        let stored_a = a.and_then(|values| values.get(port));
                        let stored_b = b.and_then(|values| values.get(port));
                        if let Some((child_a, child_b)) = children
                            && child_a.interface.inputs.iter().any(|item| item.id == *port && live_input(&item.shape))
                        {
                            stored_a.or_else(|| child_a.input_defaults.get(port)).is_some()
                                == stored_b.or_else(|| child_b.input_defaults.get(port)).is_some()
                        } else {
                            same_json(stored_a, stored_b)
                        }
                    })
                })
                && left.nodes.iter().zip(&right.nodes).all(|(a, b)| {
                    match (&a.kind, &b.kind) {
                        (super::NodeKind::Literal { value: a, .. }, super::NodeKind::Literal { value: b, .. }) => {
                            a.to_string() == b.to_string()
                        }
                        _ => true,
                    }
                })
                && left.contract == right.contract
                && left.parameters.len() == right.parameters.len()
                && left.parameters.iter().zip(&right.parameters).all(|(a, b)| {
                    a.id == b.id && a.shape == b.shape
                })
        })
    }

    fn compare_render_graph(
        &self,
        other: &Self,
        equivalent: impl Fn(&super::NodeTree, &super::NodeTree) -> bool,
    ) -> bool {
        if std::ptr::eq(self, other) {
            return true;
        }
        if self.render_tree != other.render_tree {
            return false;
        }

        let mut pending: Vec<_> = self.render_tree.into_iter().collect();
        let mut visited = HashSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            match (self.trees.get(&id), other.trees.get(&id)) {
                (Some(left), Some(right)) if Arc::ptr_eq(left, right) || equivalent(left, right) => {
                    pending.extend(left.live_dependencies());
                }
                (None, None) => {}
                _ => return false,
            }
        }
        true
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        storage::open_project(path.as_ref())
    }
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        storage::save_project(path.as_ref(), self)
    }

    pub fn save_copy(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        storage::save_new_project(path.as_ref(), self)
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        let diagnostics = validate_trees(&self.trees);
        if !diagnostics.is_empty() {
            return Err(Error::InvalidGraph(diagnostics));
        }
        if self.id.is_nil() {
            return Err(Error::InvalidDocument("project ID is nil"));
        }
        if self.render_tree.is_some_and(|id| {
            !self.trees.get(&id).is_some_and(|tree| {
                matches!(tree.contract, super::OutputContract::DistanceField { .. })
            })
        }) {
            return Err(Error::InvalidDocument(
                "render tree must declare a distance field",
            ));
        }
        if self.editor_tree.is_some_and(|id| !self.trees.contains_key(&id)) {
            return Err(Error::InvalidDocument("editor tree is missing"));
        }
        if let Some(preset) = self.formula_preset() {
            crate::legacy_preset::validate_values(preset).map_err(Error::InvalidPreset)?;
        }
        if let Some(scene) = self.scene() {
            if self.formula_preset.is_none() || !scene.options.is_object() {
                return Err(Error::InvalidDocument("invalid scene settings"));
            }
            if let Environment::Embedded { resource } = scene.environment {
                self.require_resource(resource, ResourceKind::RadianceHdr)?;
            }
        }
        for (tree, positions) in &self.graph_positions {
            let Some(tree) = self.trees.get(tree) else {
                return Err(Error::InvalidDocument(
                    "node layout refers to a missing tree",
                ));
            };
            let ids: HashSet<_> = tree.nodes.iter().map(|node| node.id).collect();
            if positions
                .iter()
                .any(|(id, xy)| !ids.contains(id) || xy.iter().any(|v| !v.is_finite()))
            {
                return Err(Error::InvalidDocument("invalid node position"));
            }
        }
        if self.interface_positions.iter().any(|(tree, positions)| {
            !self.trees.contains_key(tree) || positions.iter().flatten().flatten().any(|v| !v.is_finite())
        }) {
            return Err(Error::InvalidDocument("invalid tree interface position"));
        }
        if self
            .active_workspace
            .is_some_and(|id| !self.workspaces.contains_key(&id))
        {
            return Err(Error::InvalidDocument("active workspace is missing"));
        }
        for (&id, workspace) in &self.workspaces {
            if id.is_nil() || id != workspace.id {
                return Err(Error::InvalidDocument("invalid workspace ID"));
            }
            workspace.layout.validate()?;
        }
        for (&id, preset) in &self.presets {
            if id.is_nil() || id != preset.id {
                return Err(Error::InvalidDocument("invalid preset ID"));
            }
            crate::legacy_preset::validate_values(&preset.legacy_values)
                .map_err(Error::InvalidPreset)?;
            if let Some(reference) = preset.preview {
                self.require_resource(reference, ResourceKind::PreviewPng)?;
            }
            if let Environment::Embedded { resource } = preset.environment {
                self.require_resource(resource, ResourceKind::RadianceHdr)?;
            }
            if preset.render_tree.is_some_and(|tree| !self.trees.contains_key(&tree)) {
                return Err(Error::InvalidDocument("a preset render tree is missing"));
            }
            if preset.scene_options.as_ref().is_some_and(|options| !options.is_object()) {
                return Err(Error::InvalidDocument("invalid preset scene settings"));
            }
        }
        if self.resources.keys().any(Id::is_nil) {
            return Err(Error::InvalidDocument("resource ID is nil"));
        }
        Ok(())
    }

    fn insert_preset(
        &mut self,
        mut preset: ProjectPreset,
        resources: BTreeMap<Id, Resource>,
    ) -> Result<(), Error> {
        if resources.keys().any(|id| self.resources.contains_key(id)) {
            return Err(Error::InvalidDocument(
                "preset or resource ID already exists",
            ));
        }
        // A resource whose bytes the project already holds is reused instead of stored
        // again, so a picture shared by many presets (the HDRI) is kept once.
        let mut reused = BTreeMap::new();
        for (id, resource) in resources {
            match self.find_resource(resource.kind, &resource.bytes) {
                Some(existing) => {
                    reused.insert(id, existing);
                }
                None => {
                    self.resources.insert(id, resource);
                }
            }
        }
        let reuse = |id: Id| reused.get(&id).copied().unwrap_or(id);
        preset.preview = preset.preview.map(reuse);
        if let Environment::Embedded { resource } = &mut preset.environment {
            *resource = reuse(*resource);
        }
        self.presets.insert(preset.id, preset);
        Ok(())
    }

    /// Drops the resources of a preset that was removed or replaced when no remaining preset
    /// and not the project scene refers to them.
    fn release_preset_resources(&mut self, removed: &ProjectPreset) {
        let remaining: HashSet<_> = self.presets.values().flat_map(preset_resources).collect();
        for resource in preset_resources(removed) {
            if !remaining.contains(&resource)
                && !self.scene.as_ref().is_some_and(|scene| scene.environment == Environment::Embedded { resource })
            {
                self.resources.remove(&resource);
            }
        }
    }

    /// Id of a resource of this kind whose bytes are exactly `bytes`, if the project holds one.
    /// A picture used by several presets is stored once by reusing this id.
    pub fn find_resource(&self, kind: ResourceKind, bytes: &[u8]) -> Option<Id> {
        self.resources
            .iter()
            .find(|(_, resource)| resource.kind == kind && &*resource.bytes == bytes)
            .map(|(&id, _)| id)
    }

    fn require_resource(&self, id: Id, kind: ResourceKind) -> Result<(), Error> {
        if self.resources.get(&id).is_some_and(|r| r.kind == kind) {
            return Ok(());
        }
        Err(Error::InvalidDocument(
            "a preset resource is missing or has the wrong kind",
        ))
    }
}

fn live_part(tree: &super::NodeTree) -> std::borrow::Cow<'_, super::NodeTree> {
    match tree.without_dead_nodes() {
        Some(pruned) => std::borrow::Cow::Owned(pruned),
        None => std::borrow::Cow::Borrowed(tree),
    }
}

fn live_input(shape: &PortShape) -> bool {
    matches!(MathType::from_shape(shape, Precision::Fp32),
        Some(MathType::I32 | MathType::Float { precision: Precision::Fp32 }))
}

fn same_json(a: Option<&serde_json::Value>, b: Option<&serde_json::Value>) -> bool {
    // Literal swaps between signed zeros can alter shader behavior.
    a.map(ToString::to_string) == b.map(ToString::to_string)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectPreset {
    pub id: Id,
    pub name: String,
    pub legacy_values: Vec<f32>,
    pub preview: Option<Id>,
    pub environment: Environment,
    /// Render tree this preset points at. Trees are stored once in the project and shared by
    /// every preset that names them (format 4; empty in older files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_tree: Option<Id>,
    /// Look settings of the scene as the desktop application writes them (format 4; empty in
    /// older files). Output size, samples and file settings are not part of a preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_options: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectScene {
    /// Settings interpreted by the desktop application.
    pub options: serde_json::Value,
    pub environment: Environment,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Environment {
    Uniform,
    Embedded { resource: Id },
    Missing { original: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    PreviewPng,
    RadianceHdr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resource {
    pub kind: ResourceKind,
    pub bytes: Arc<[u8]>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: Id,
    pub name: String,
    pub layout: Layout,
}

/// Persistent editor areas inside one application window. Maximization is a transient UI overlay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "layout", rename_all = "snake_case")]
pub enum Layout {
    Area(Area),
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<Layout>,
        second: Box<Layout>,
    },
}

impl Layout {
    fn clean_node_views(&mut self, trees: &TreeSet, editor_tree: Option<Id>) {
        match self {
            Self::Area(area) => {
                if let Some(view) = &mut area.node_view {
                    view.retain_valid_nodes(trees, editor_tree);
                }
            }
            Self::Split { first, second, .. } => {
                first.clean_node_views(trees, editor_tree);
                second.clean_node_views(trees, editor_tree);
            }
        }
    }

    pub fn forget_tree(&mut self, id: Id) {
        match self {
            Self::Area(area) => {
                if let Some(view) = &mut area.node_view
                    && view.pinned_tree == Some(id)
                {
                    view.pinned_tree = None;
                    view.group_path.clear();
                    view.selection.clear();
                }
            }
            Self::Split { first, second, .. } => {
                first.forget_tree(id);
                second.forget_tree(id);
            }
        }
    }

    fn validate(&self) -> Result<(), Error> {
        let mut pending = vec![(self, 0)];
        let mut ids = HashSet::new();
        while let Some((layout, depth)) = pending.pop() {
            if depth > MAX_LAYOUT_DEPTH {
                return Err(Error::InvalidDocument("workspace layout is too deep"));
            }
            match layout {
                Layout::Area(area) => {
                    if area.id.is_nil() || !ids.insert(area.id) {
                        return Err(Error::InvalidDocument("invalid or duplicate area ID"));
                    }
                    if area.node_view.as_ref().is_some_and(|view| {
                        !view.zoom.is_finite()
                            || view.zoom <= 0.0
                            || view.offset.iter().any(|x| !x.is_finite())
                            || view.panel_widths.iter().flatten().any(|x| !x.is_finite() || *x <= 0.0)
                    }) {
                        return Err(Error::InvalidDocument("invalid node editor view"));
                    }
                }
                Layout::Split {
                    ratio,
                    first,
                    second,
                    ..
                } => {
                    if !(0.0 < *ratio && *ratio < 1.0) {
                        return Err(Error::InvalidDocument("invalid workspace split ratio"));
                    }
                    pending.extend([(first.as_ref(), depth + 1), (second.as_ref(), depth + 1)]);
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub id: Id,
    pub editor: EditorKind,
    pub node_view: Option<NodeView>,
}

impl Area {
    pub fn new(editor: EditorKind) -> Self {
        Self {
            id: Id::new_v4(),
            editor,
            node_view: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeView {
    pub pinned_tree: Option<Id>,
    /// Instance IDs from the root to the currently viewed nested group.
    pub group_path: Vec<Id>,
    pub zoom: f32,
    pub offset: [f32; 2],
    pub selection: Vec<Id>,
    #[serde(default)]
    pub panel_widths: [Option<f32>; 2],
    #[serde(default)]
    pub hidden_panels: [bool; 2],
}

impl NodeView {
    pub fn retain_valid_nodes(&mut self, trees: &TreeSet, editor_tree: Option<Id>) -> Option<Id> {
        if self.pinned_tree.is_some_and(|id| !trees.contains_key(&id)) {
            self.pinned_tree = None;
            self.group_path.clear();
            self.selection.clear();
        }
        let mut current = self.pinned_tree.or(editor_tree);
        let mut depth = 0;
        for id in &self.group_path {
            let next = current.and_then(|tree| trees.get(&tree))
                .and_then(|tree| tree.nodes.iter().find(|node| node.id == *id))
                .and_then(|node| node.kind.referenced_tree())
                .filter(|id| trees.contains_key(id));
            let Some(next) = next else { break };
            current = Some(next);
            depth += 1;
        }
        if depth != self.group_path.len() {
            self.group_path.truncate(depth);
            self.selection.clear();
        }
        let tree = current.and_then(|id| trees.get(&id));
        self.selection.retain(|id| tree.is_some_and(|tree| tree.nodes.iter().any(|node| node.id == *id)));
        current
    }
}

impl Default for NodeView {
    fn default() -> Self {
        Self {
            pinned_tree: None,
            group_path: Vec::new(),
            zoom: 1.0,
            offset: [0.0; 2],
            selection: Vec::new(),
            panel_widths: [None; 2],
            hidden_panels: [false; 2],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorKind {
    Viewport,
    NodeEditor,
    Properties,
    Evaluation,
    Presets,
    Performance,
}

pub enum Edit<'a> {
    PutTree(NodeTree),
    PutCase {
        tree: Id,
        case: MathCase,
    },
    RemoveTree(Id),
    ClearNodePositions(Id),
    SetInterfacePosition { tree: Id, output: bool, position: [f32; 2] },
    SelectRenderTree(Option<Id>),
    SetNodePosition {
        tree: Id,
        node: Id,
        position: [f32; 2],
    },
    ImportTree {
        source: Catalog<'a>,
        root: Id,
        collision: CollisionPolicy,
    },
    ImportRenderTree {
        project: &'a Project,
        root: Id,
    },
    MakeSingleUser {
        owner: Id,
        node: Id,
    },
    AddPreset {
        preset: ProjectPreset,
        resources: BTreeMap<Id, Resource>,
    },
    /// Replaces the preset with the same id. Resources the old preset used and nothing else
    /// refers to are dropped.
    UpdatePreset {
        preset: ProjectPreset,
        resources: BTreeMap<Id, Resource>,
    },
    RenamePreset(Id, String),
    RemovePreset(Id),
    PutWorkspace(Workspace),
    SetActiveWorkspace(Id),
    RemoveWorkspace(Id),
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub revision: u64,
    pub tree_results: Vec<Id>,
}

pub struct ProjectSession {
    current: Arc<Project>,
    revision: u64,
    undo: VecDeque<Arc<Project>>,
    redo: Vec<Arc<Project>>,
}

impl ProjectSession {
    pub fn new(project: Project) -> Self {
        Self::from_snapshot(Arc::new(project))
    }

    pub fn from_snapshot(current: Arc<Project>) -> Self {
        Self {
            current,
            revision: 0,
            undo: VecDeque::new(),
            redo: Vec::new(),
        }
    }

    pub fn project(&self) -> &Project {
        &self.current
    }
    pub fn snapshot(&self) -> Arc<Project> {
        self.current.clone()
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn transact<'a>(
        &mut self,
        expected: u64,
        edits: impl IntoIterator<Item = Edit<'a>>,
    ) -> Result<Receipt, Error> {
        self.check_revision(expected)?;
        let mut candidate = (*self.current).clone();
        let mut tree_results = Vec::new();
        for edit in edits {
            candidate.apply(edit, &mut tree_results)?;
        }
        candidate.validate()?;
        if candidate != *self.current {
            self.advance()?;
            let previous = std::mem::replace(&mut self.current, Arc::new(candidate));
            self.push_undo(previous);
            self.redo.clear();
        }
        Ok(Receipt {
            revision: self.revision,
            tree_results,
        })
    }

    pub fn undo(&mut self, expected: u64) -> Result<bool, Error> {
        self.check_revision(expected)?;
        if self.undo.is_empty() {
            return Ok(false);
        }
        self.advance()?;
        let previous = self.undo.pop_back().unwrap();
        self.redo
            .push(std::mem::replace(&mut self.current, previous));
        Ok(true)
    }

    pub fn redo(&mut self, expected: u64) -> Result<bool, Error> {
        self.check_revision(expected)?;
        if self.redo.is_empty() {
            return Ok(false);
        }
        self.advance()?;
        let next = self.redo.pop().unwrap();
        let previous = std::mem::replace(&mut self.current, next);
        self.push_undo(previous);
        Ok(true)
    }

    fn check_revision(&self, expected: u64) -> Result<(), Error> {
        if expected != self.revision {
            return Err(Error::Conflict {
                expected,
                current: self.revision,
            });
        }
        Ok(())
    }

    fn advance(&mut self) -> Result<(), Error> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or(Error::RevisionOverflow)?;
        Ok(())
    }

    fn push_undo(&mut self, previous: Arc<Project>) {
        if self.undo.len() == HISTORY_LIMIT {
            self.undo.pop_front();
        }
        self.undo.push_back(previous);
    }
}

impl Project {
    fn apply(&mut self, edit: Edit<'_>, tree_results: &mut Vec<Id>) -> Result<(), Error> {
        match edit {
            Edit::PutTree(mut tree) => {
                check_editable(tree.id)?;
                tree.input_values.retain(|id, _| tree.nodes.iter().any(|node| node.id == *id));
                tree.node_locks.retain(|lock| match lock {
                    super::NodeLock::Node(id) => tree.nodes.iter().any(|node| node.id == *id),
                    _ => true,
                });
                tree.upgrade_schema_for_edit();
                if let Some(positions) = self.graph_positions.get_mut(&tree.id) {
                    let ids: HashSet<_> = tree.nodes.iter().map(|node| node.id).collect();
                    positions.retain(|node, _| ids.contains(node));
                    if positions.is_empty() {
                        self.graph_positions.remove(&tree.id);
                    }
                }
                self.trees.insert(tree.id, Arc::new(tree));
            }
            Edit::PutCase { tree, case } => {
                check_editable(tree)?;
                let tree =
                    Arc::make_mut(self.trees.get_mut(&tree).ok_or(Error::MissingTree(tree))?);
                if let Some(existing) = tree.tests.iter_mut().find(|item| item.id == case.id) {
                    *existing = case;
                } else {
                    tree.tests.push(case);
                }
            }
            Edit::RemoveTree(id) => {
                check_editable(id)?;
                self.trees.remove(&id).ok_or(Error::MissingTree(id))?;
                self.graph_positions.remove(&id);
                self.interface_positions.remove(&id);
                if self.render_tree == Some(id) {
                    self.render_tree = None;
                }
                if self.editor_tree == Some(id) {
                    self.editor_tree = None;
                }
                for workspace in self.workspaces.values_mut() {
                    workspace.layout.forget_tree(id);
                }
            }
            Edit::ClearNodePositions(id) => {
                check_editable(id)?;
                if !self.trees.contains_key(&id) {
                    return Err(Error::MissingTree(id));
                }
                self.graph_positions.remove(&id);
                self.interface_positions.remove(&id);
            }
            Edit::SetInterfacePosition { tree, output, position } => {
                self.interface_positions.entry(tree).or_default()[usize::from(output)] = Some(position);
            }
            Edit::SelectRenderTree(tree) => self.render_tree = tree,
            Edit::SetNodePosition {
                tree,
                node,
                position,
            } => {
                self.graph_positions
                    .entry(tree)
                    .or_default()
                    .insert(node, position);
            }
            Edit::ImportTree {
                source,
                root,
                collision,
            } => {
                let (root, trees) = source.import(&self.trees, root, collision)?;
                self.trees.extend(trees);
                tree_results.push(root);
            }
            Edit::ImportRenderTree { project, root } => {
                let (root, trees) = Catalog::Project(project).import(&self.trees, root, CollisionPolicy::Copy)?;
                for (&id, tree) in &trees {
                    let source = if project.trees.contains_key(&id) { id } else { tree.metadata.derived_from.unwrap_or(id) };
                    if let Some(positions) = project.graph_positions.get(&source) {
                        self.graph_positions.insert(id, positions.clone());
                    }
                    if let Some(positions) = project.interface_positions.get(&source) {
                        self.interface_positions.insert(id, *positions);
                    }
                }
                self.trees.extend(trees);
                self.render_tree = Some(root);
                tree_results.push(root);
            }
            Edit::MakeSingleUser { owner, node } => {
                tree_results.push(self.single_user(owner, node)?)
            }
            Edit::AddPreset { preset, resources } => {
                if self.presets.contains_key(&preset.id) {
                    return Err(Error::InvalidDocument(
                        "preset or resource ID already exists",
                    ));
                }
                self.insert_preset(preset, resources)?;
            }
            Edit::UpdatePreset { preset, resources } => {
                let old = self
                    .presets
                    .remove(&preset.id)
                    .ok_or(Error::InvalidDocument("preset is missing"))?;
                self.insert_preset(preset, resources)?;
                self.release_preset_resources(&old);
            }
            Edit::RenamePreset(id, name) => {
                self.presets
                    .get_mut(&id)
                    .ok_or(Error::InvalidDocument("preset is missing"))?
                    .name = name;
            }
            Edit::RemovePreset(id) => {
                let removed = self
                    .presets
                    .remove(&id)
                    .ok_or(Error::InvalidDocument("preset is missing"))?;
                self.release_preset_resources(&removed);
            }
            Edit::PutWorkspace(workspace) => {
                self.workspaces.insert(workspace.id, workspace);
            }
            Edit::SetActiveWorkspace(id) => {
                self.active_workspace = Some(id);
            }
            Edit::RemoveWorkspace(id) => {
                self.workspaces
                    .remove(&id)
                    .ok_or(Error::InvalidDocument("workspace is missing"))?;
                if self.active_workspace == Some(id) {
                    self.active_workspace = self.workspaces.first_key_value().map(|(&id, _)| id);
                }
            }
        }
        Ok(())
    }

    fn single_user(&mut self, owner: Id, node: Id) -> Result<Id, Error> {
        check_editable(owner)?;
        let parent = self.trees.get(&owner).ok_or(Error::MissingTree(owner))?;
        let mut parent = (**parent).clone();
        let instance = parent
            .nodes
            .iter_mut()
            .find(|candidate| candidate.id == node);
        let Some(tree) = instance.and_then(|node| node.kind.referenced_tree_mut()) else {
            return Err(Error::NotAGroup { tree: owner, node });
        };
        let mut copy = (**self.trees.get(tree).ok_or(Error::MissingTree(*tree))?).clone();
        copy.metadata.derived_from = Some(copy.id);
        copy.id = Id::new_v4();
        *tree = copy.id;
        self.trees.insert(owner, Arc::new(parent));
        let id = copy.id;
        self.trees.insert(id, Arc::new(copy));
        Ok(id)
    }
}

fn check_editable(id: Id) -> Result<(), Error> {
    if CoreLibrary::contains(id) {
        return Err(Error::ReadOnlyTree(id));
    }
    Ok(())
}

fn preset_resources(preset: &ProjectPreset) -> impl Iterator<Item = Id> {
    let hdri = match preset.environment {
        Environment::Embedded { resource } => Some(resource),
        _ => None,
    };
    [preset.preview, hdri].into_iter().flatten()
}
