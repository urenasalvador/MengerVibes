// SPDX-License-Identifier: GPL-3.0-only

//! Presets stored inside the project: a saved look (values, scene graph, environment) that
//! points at trees the project already holds. Output size, samples and file settings are not
//! part of a preset.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use mengervibes::math_graph::{
    Edit, Environment, Id, LegacyImport, Project, ProjectPreset, ProjectSession, Resource, ResourceKind,
};
use serde::{Deserialize, Serialize};

use super::{GraphWorkspace, SavedProjectSettings, evaluation, scene};
use crate::{App, preset_gallery::Card};

/// What `ProjectPreset::scene_options` holds.
#[derive(Serialize, Deserialize)]
struct PresetLook {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scene_graph: Option<scene::SceneGraph>,
    #[serde(default)]
    view_camera: bool,
}

impl GraphWorkspace {
    /// The current scene as a project preset. `id` is the preset to replace, or `None` for a
    /// new one. The HDRI, when there is one, comes back as a resource for `Edit::AddPreset` or
    /// `Edit::UpdatePreset`, which reuse a picture the project already holds.
    pub(super) fn capture_preset(
        &mut self,
        app: &App,
        name: &str,
        id: Option<Id>,
    ) -> Result<(ProjectPreset, BTreeMap<Id, Resource>), String> {
        self.ensure_project();
        let render_tree = self.project().render_tree().ok_or("Choose a render tree before saving a preset")?;
        let look = PresetLook {
            scene_graph: self.scene.clone().or_else(|| Some(scene::SceneGraph::from_app(app, Some(render_tree)))),
            view_camera: app.scene_frame.view_camera,
        };
        let scene_options = serde_json::to_value(look).map_err(|error| error.to_string())?;
        let mut resources = BTreeMap::new();
        let environment = match &app.hdri {
            Some(panorama) => {
                let resource = Id::new_v4();
                resources.insert(resource, Resource { kind: ResourceKind::RadianceHdr, bytes: panorama.bytes.clone() });
                Environment::Embedded { resource }
            }
            None => Environment::Uniform,
        };
        let preset = ProjectPreset {
            id: id.unwrap_or_else(new_preset_id),
            name: name.into(),
            legacy_values: app.preset_values().to_vec(),
            preview: None,
            environment,
            render_tree: Some(render_tree),
            scene_options: Some(scene_options),
        };
        Ok((preset, resources))
    }

    /// Loads a project preset: its values, environment and scene graph, with its render tree
    /// selected. A preset without a render tree (converted from an old file) goes through the
    /// old conversion instead.
    pub(super) fn apply_preset(&mut self, app: &mut App, preset: &ProjectPreset) -> bool {
        self.ensure_project();
        let Some(root) = preset.render_tree else {
            app.apply_project_preset(self.project(), preset);
            self.convert_old_scene(app, false);
            return true;
        };
        if !self.project().trees().contains_key(&root) {
            self.status = format!("The render tree of preset {} no longer exists.", preset.name);
            return false;
        }
        let look = preset.scene_options.clone()
            .and_then(|options| serde_json::from_value::<PresetLook>(options).ok());
        if self.transact([Edit::SelectRenderTree(Some(root))]).is_none() {
            return false;
        }
        self.active_tree = Some(root);
        app.restore_scene(&preset.legacy_values);
        app.apply_project_environment(self.project(), &preset.environment);
        let view_camera = look.as_ref().is_some_and(|look| look.view_camera);
        // A scene graph that names a tree the project no longer holds cannot be used.
        self.scene = look.and_then(|look| look.scene_graph).filter(|graph| {
            graph.field_ids().all(|field| self.project().trees().contains_key(&field))
        });
        if self.scene.is_none() {
            self.scene = self.legacy_preset_graph(app);
        }
        app.preset_status = format!("Loaded {}", preset.name);
        app.scene_frame = scene::SceneFrame { view_camera, ..Default::default() };
        self.scene_view = Default::default();
        self.scene_assets = Default::default();
        app.last_scene.clear();
        true
    }
}

/// A preset id that sorts after every id made before it, so the gallery lists presets in the
/// order they were added: the first 48 bits are the time in milliseconds (never the same one
/// twice in this run), the rest random.
fn new_preset_id() -> Id {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64);
    let previous = LAST
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |last| Some(now.max(last + 1)))
        .unwrap_or_else(|value| value);
    let millis = now.max(previous + 1);
    let random = Id::new_v4().as_u128() & ((1_u128 << 80) - 1);
    Id::from_u128((u128::from(millis) << 80) | random)
}

#[cfg(windows)]
const PRESET_FILTER: &str = "MengerVibes preset (*.mvpreset, old *.txt)\0*.mvpreset;*.txt\0";

/// What a `.mvpreset` file holds, in either format: a project with one preset (written by the
/// export) or an old file with the values and scene settings of a whole project.
struct Incoming {
    name: Option<String>,
    values: Vec<f32>,
    root: Id,
    graph: Option<scene::SceneGraph>,
    view_camera: bool,
    environment: Environment,
    preview: Option<Id>,
}

impl Incoming {
    fn read(source: &Project) -> Result<Self, String> {
        if source.presets().len() == 1
            && let Some(preset) = source.presets().values().next()
            && let Some(root) = preset.render_tree
        {
            let look = preset.scene_options.clone().and_then(|options| serde_json::from_value::<PresetLook>(options).ok());
            return Ok(Self {
                name: Some(preset.name.clone()),
                values: preset.legacy_values.clone(),
                root,
                view_camera: look.as_ref().is_some_and(|look| look.view_camera),
                graph: look.and_then(|look| look.scene_graph),
                environment: preset.environment.clone(),
                preview: preset.preview,
            });
        }
        let root = source.render_tree().ok_or("The file has no render tree")?;
        let values = source.formula_preset().ok_or("The file has no preset values")?.to_vec();
        let settings = source.scene().and_then(|scene| {
            serde_json::from_value::<SavedProjectSettings<BTreeMap<Id, evaluation::Panel>>>(scene.options.clone()).ok()
        });
        Ok(Self {
            name: None,
            values,
            root,
            view_camera: settings.as_ref().and_then(|settings| settings.preset_view_camera).unwrap_or(false),
            graph: settings.and_then(|settings| settings.scene_graph),
            environment: source.scene().map_or(Environment::Uniform, |scene| scene.environment.clone()),
            preview: None,
        })
    }
}

/// The result of importing a folder of old presets.
#[derive(Default)]
pub(crate) struct ImportReport {
    pub imported: usize,
    pub already_there: usize,
    pub failed: Vec<String>,
}

impl GraphWorkspace {
    /// The presets of the open project, in the order they were added.
    pub(super) fn preset_cards(&self) -> Vec<Card> {
        let project = self.project();
        project.presets().values().map(|preset| Card {
            id: preset.id,
            name: preset.name.clone(),
            preview: preset.preview.and_then(|resource| {
                project.resources().get(&resource).map(|asset| (resource, asset.bytes.clone()))
            }),
        }).collect()
    }

    pub(crate) fn add_preset(&mut self, app: &App) -> Result<Id, String> {
        self.ensure_project();
        let taken: Vec<_> = self.project().presets().values().map(|preset| preset.name.clone()).collect();
        let number = (taken.len() + 1..)
            .find(|number| !taken.contains(&format!("Preset {number}")))
            .expect("an unused preset number");
        let (preset, resources) = self.capture_preset(app, &format!("Preset {number}"), None)?;
        let id = preset.id;
        if self.apply([Edit::AddPreset { preset, resources }]) { Ok(id) } else { Err(self.status.clone()) }
    }

    /// Replaces the preset with the current scene, keeping its name and, until a new capture
    /// arrives, its preview.
    pub(crate) fn update_preset(&mut self, app: &App, id: Id) -> Result<(), String> {
        let existing = self.project().presets().get(&id).cloned().ok_or("The preset no longer exists")?;
        let (mut preset, resources) = self.capture_preset(app, &existing.name, Some(id))?;
        preset.preview = existing.preview;
        if self.apply([Edit::UpdatePreset { preset, resources }]) { Ok(()) } else { Err(self.status.clone()) }
    }

    pub(crate) fn remove_preset(&mut self, id: Id) -> bool {
        self.apply([Edit::RemovePreset(id)])
    }

    pub(crate) fn rename_preset(&mut self, id: Id, name: String) -> bool {
        self.apply([Edit::RenamePreset(id, name)])
    }

    /// Stores the PNG captured from the viewport as the preview of a preset.
    pub(crate) fn set_preset_preview(&mut self, id: Id, png: Vec<u8>) -> bool {
        let Some(mut preset) = self.project().presets().get(&id).cloned() else {
            return false;
        };
        let resource = Id::new_v4();
        preset.preview = Some(resource);
        let resources = BTreeMap::from([(resource, Resource { kind: ResourceKind::PreviewPng, bytes: png.into() })]);
        self.apply([Edit::UpdatePreset { preset, resources }])
    }

    pub(crate) fn load_preset(&mut self, app: &mut App, id: Id) -> bool {
        let Some(preset) = self.project().presets().get(&id).cloned() else {
            self.status = "The preset no longer exists.".into();
            return false;
        };
        self.apply_preset(app, &preset)
    }
}

impl GraphWorkspace {
    /// Adds the preset in `source` to the open project. The trees it needs come along (a tree
    /// the project already holds with the same id and content is reused, anything else is
    /// copied under new ids), the HDRI and preview are stored once, and the render tree the
    /// project had stays selected. `None` means a preset with that name and those values is
    /// already in the project.
    fn import_preset_project(
        &mut self,
        source: &Project,
        fallback_name: &str,
        preview: Option<Arc<[u8]>>,
        skip_same: bool,
    ) -> Result<Option<Id>, String> {
        self.ensure_project();
        let incoming = Incoming::read(source)?;
        let name = incoming.name.clone().unwrap_or_else(|| fallback_name.to_owned());
        if skip_same && self.project().presets().values().any(|preset| preset.name == name && preset.legacy_values == incoming.values) {
            return Ok(None);
        }
        let name = if skip_same { name } else { self.unique_preset_name(&name) };
        let fields = Self::preset_fields(incoming.graph.as_ref(), source, incoming.root);
        let previous = self.project().render_tree();
        let mut edits: Vec<Edit> = fields.iter().map(|&root| Edit::ImportRenderTree { project: source, root }).collect();
        edits.push(Edit::SelectRenderTree(previous));
        let receipt = self.transact(edits).ok_or_else(|| self.status.clone())?;
        let imported_root = *receipt.tree_results.last().ok_or("The render tree was not imported")?;
        let mut graph = incoming.graph;
        if let Some(graph) = &mut graph {
            for (&field, &imported) in fields.iter().zip(&receipt.tree_results) {
                graph.remap_field(field, Some(imported));
            }
        }
        let mut resources = BTreeMap::new();
        let environment = match incoming.environment {
            Environment::Embedded { resource } => match source.resources().get(&resource) {
                Some(asset) => {
                    let id = Id::new_v4();
                    resources.insert(id, Resource { kind: ResourceKind::RadianceHdr, bytes: asset.bytes.clone() });
                    Environment::Embedded { resource: id }
                }
                None => Environment::Missing { original: "the embedded HDRI".into() },
            },
            other => other,
        };
        let preview = incoming
            .preview
            .and_then(|resource| source.resources().get(&resource).map(|asset| asset.bytes.clone()))
            .or(preview)
            .map(|bytes| {
                let id = Id::new_v4();
                resources.insert(id, Resource { kind: ResourceKind::PreviewPng, bytes });
                id
            });
        let look = PresetLook { scene_graph: graph, view_camera: incoming.view_camera };
        let preset = ProjectPreset {
            id: new_preset_id(),
            name,
            legacy_values: incoming.values,
            preview,
            environment,
            render_tree: Some(imported_root),
            scene_options: Some(serde_json::to_value(look).map_err(|error| error.to_string())?),
        };
        let id = preset.id;
        if self.apply([Edit::AddPreset { preset, resources }]) { Ok(Some(id)) } else { Err(self.status.clone()) }
    }

    /// `name`, or `name (2)`, `name (3)`… when the project already has a preset with that name.
    fn unique_preset_name(&self, name: &str) -> String {
        let taken = |candidate: &str| self.project().presets().values().any(|preset| preset.name == candidate);
        if !taken(name) {
            return name.to_owned();
        }
        (2..).map(|n| format!("{name} ({n})")).find(|candidate| !taken(candidate)).unwrap_or_default()
    }

    /// Imports a `.mvpreset` file (written by the export, or an old one) or an old text preset
    /// as a new preset.
    pub(crate) fn import_preset_file(&mut self, path: &Path) -> Result<Option<Id>, String> {
        let name = path.file_stem().map(|stem| stem.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Imported preset".into());
        if path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("txt")) {
            return self.import_legacy_text(path, &name, false);
        }
        let source = Project::open(path).map_err(|error| error.to_string())?;
        self.import_preset_project(&source, &name, None, false)
    }

    /// Writes a preset as a standalone `.mvpreset`: a project with that one preset and only the
    /// trees, HDRI and preview it needs.
    pub(crate) fn export_preset(&self, id: Id, path: &Path) -> Result<(), String> {
        let preset = self.project().presets().get(&id).cloned().ok_or("The preset no longer exists")?;
        let root = preset.render_tree.ok_or("This preset comes from an old text file and has no scene tree to export")?;
        let look = preset.scene_options.clone().and_then(|options| serde_json::from_value::<PresetLook>(options).ok());
        let fields = Self::preset_fields(look.as_ref().and_then(|look| look.scene_graph.as_ref()), self.project(), root);
        let mut file = ProjectSession::new(Project::new(preset.name.clone()));
        file.transact(0, fields.iter().map(|&root| Edit::ImportRenderTree { project: self.project(), root }))
            .map_err(|error| error.to_string())?;
        // The file starts empty, so the trees keep their ids and the preset needs no remapping.
        let mut resources = BTreeMap::new();
        for resource in [preset.preview, match preset.environment {
            Environment::Embedded { resource } => Some(resource),
            _ => None,
        }].into_iter().flatten() {
            if let Some(asset) = self.project().resources().get(&resource) {
                resources.insert(resource, Resource { kind: asset.kind, bytes: asset.bytes.clone() });
            }
        }
        let revision = file.revision();
        file.transact(revision, [Edit::AddPreset { preset, resources }]).map_err(|error| error.to_string())?;
        file.project().save(path).map_err(|error| error.to_string())
    }

    /// Imports the old `slot_N` presets of a folder (`.mvpreset` and `.txt`, with their name
    /// and preview files). Removed slots are skipped, and so is a preset the project already
    /// holds. The files are only read.
    pub(crate) fn import_preset_folder(&mut self, directory: &Path) -> Result<ImportReport, String> {
        let entries = std::fs::read_dir(directory)
            .map_err(|error| format!("Could not read {}: {error}", directory.display()))?;
        let mut slots = BTreeSet::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let number = path.file_stem().and_then(|stem| stem.to_str())
                .and_then(|stem| stem.strip_prefix("slot_"))
                .and_then(|number| number.parse::<u64>().ok());
            let known = matches!(path.extension().and_then(|extension| extension.to_str()), Some("txt" | "mvpreset"));
            if let (Some(number), true) = (number, known) {
                slots.insert(number);
            }
        }
        let mut report = ImportReport::default();
        for number in slots {
            let file = |extension: &str| directory.join(format!("slot_{number}.{extension}"));
            if file("removed").exists() {
                continue;
            }
            let name = std::fs::read_to_string(file("name")).ok()
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("Preset {number}"));
            let result = if file("mvpreset").is_file() {
                let preview: Option<Arc<[u8]>> = std::fs::read(file("png")).ok()
                    .filter(|bytes| image::load_from_memory(bytes).is_ok())
                    .map(Arc::from);
                Project::open(file("mvpreset"))
                    .map_err(|error| error.to_string())
                    .and_then(|source| self.import_preset_project(&source, &name, preview, true))
            } else {
                self.import_legacy_text(&file("txt"), &name, true)
            };
            match result {
                Ok(Some(_)) => report.imported += 1,
                Ok(None) => report.already_there += 1,
                Err(error) => report.failed.push(format!("slot_{number}: {error}")),
            }
        }
        Ok(report)
    }

    /// Windows: a file dialog (`None` when cancelled). Elsewhere: the path typed in the preset
    /// path field.
    #[cfg(windows)]
    fn pick_preset_file(&self, app: &App, save: bool, suggestion: &str) -> Result<Option<PathBuf>, String> {
        use crate::file_dialog::{Mode, choose};
        let (mode, title) = if save { (Mode::Save, "Export Preset") } else { (Mode::Open, "Import Preset") };
        choose(app.window.as_deref(), mode, title, PRESET_FILTER, save.then(|| Path::new(suggestion)))
    }

    #[cfg(not(windows))]
    fn pick_preset_file(&self, _app: &App, _save: bool, _suggestion: &str) -> Result<Option<PathBuf>, String> {
        Ok(Some(PathBuf::from(self.preset_path.trim())))
    }

    /// Asks where to write a preset as a `.mvpreset` and writes it. The result is the message
    /// for the status line.
    pub(crate) fn export_preset_dialog(&self, app: &App, id: Id) -> String {
        let Some(preset) = self.project().presets().get(&id) else {
            return "The preset no longer exists".into();
        };
        let stem: String = preset.name.chars()
            .map(|letter| if "\\/:*?\"<>|".contains(letter) || letter.is_control() { '_' } else { letter })
            .collect();
        let suggestion = format!("{}.mvpreset", if stem.trim().is_empty() { "Preset" } else { stem.trim() });
        let mut path = match self.pick_preset_file(app, true, &suggestion) {
            Ok(Some(path)) => path,
            Ok(None) => return "Export cancelled".into(),
            Err(error) => return format!("Export failed: {error}"),
        };
        if path.extension().is_none() {
            path.set_extension("mvpreset");
        }
        #[cfg(windows)]
        if path.exists() {
            let mut message = std::ffi::OsString::from("Replace this preset file?\n\n");
            message.push(&path);
            if !crate::file_dialog::confirm(app.window.as_deref(), "Replace Preset", &message) {
                return "Export cancelled".into();
            }
        }
        match self.export_preset(id, &path) {
            Ok(()) => format!("Exported to {}", path.display()),
            Err(error) => format!("Export failed: {error}"),
        }
    }

    /// Asks for a `.mvpreset` and adds its preset to the project. The result is the message for
    /// the status line.
    pub(crate) fn import_preset_dialog(&mut self, app: &App) -> String {
        match self.pick_preset_file(app, false, "") {
            Ok(Some(path)) => match self.import_preset_file(&path) {
                Ok(Some(_)) => "Preset imported".into(),
                Ok(None) => "Nothing imported".into(),
                Err(error) => format!("Import failed: {error}"),
            },
            Ok(None) => "Import cancelled".into(),
            Err(error) => format!("Import failed: {error}"),
        }
    }

    /// Adds the presets of the old `presets` folder to the project. The result is the message
    /// for the status line.
    pub(crate) fn import_old_presets_message(&mut self) -> String {
        match self.import_preset_folder(Path::new("presets")) {
            Ok(report) => {
                let mut message = format!("Imported {} preset(s) from the presets folder", report.imported);
                if report.already_there > 0 {
                    message += &format!("; {} already in the project", report.already_there);
                }
                if !report.failed.is_empty() {
                    message += &format!("; {} failed: {}", report.failed.len(), report.failed.join("; "));
                }
                message
            }
            Err(error) => error,
        }
    }

    /// An old positional text preset (with its `.name` and `.png` files) as a preset without a
    /// scene tree; loading it goes through the old conversion.
    fn import_legacy_text(&mut self, path: &Path, name: &str, skip_same: bool) -> Result<Option<Id>, String> {
        self.ensure_project();
        let mut import = LegacyImport::read(path).map_err(|error| error.to_string())?;
        // The caller read the same name file and chose the fallback ("Preset N", as the old
        // gallery showed it) instead of the file name.
        import.preset.name = if skip_same { name.to_owned() } else { self.unique_preset_name(name) };
        if skip_same && self.project().presets().values().any(|preset| {
            preset.name == import.preset.name && preset.legacy_values == import.preset.legacy_values
        }) {
            return Ok(None);
        }
        import.preset.id = new_preset_id();
        let id = import.preset.id;
        if self.apply([import.into_edit()]) { Ok(Some(id)) } else { Err(self.status.clone()) }
    }
}

