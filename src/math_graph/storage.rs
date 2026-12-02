// SPDX-License-Identifier: GPL-3.0-only

use super::catalog::UserLibrary;
use super::model::{Id, TreeSet};
use super::project::{Error, Project, ProjectPreset, ProjectScene, Resource, ResourceKind, Workspace};
use serde::{
    Deserialize, Serialize,
    de::{self, DeserializeOwned, MapAccess, Visitor},
};
use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
    sync::Arc,
};

const PROJECT_MAGIC: [u8; 8] = *b"MVGRAPH\0";
const LIBRARY_MAGIC: [u8; 8] = *b"MVLIBRY\0";
const PROJECT_VERSION: u32 = 4;
const LIBRARY_VERSION: u32 = 1;
const MAX_MANIFEST: usize = 16 * 1024 * 1024;
const MAX_RESOURCES: usize = 4096;
pub(super) const MAX_RESOURCE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PROJECT_BYTES: u64 = 512 * 1024 * 1024;
const HEADER_BYTES: u64 = 16;

#[derive(Serialize, Deserialize)]
struct Manifest {
    #[serde(default)]
    app_version: Option<String>,
    id: Id,
    name: String,
    #[serde(deserialize_with = "unique_map")]
    trees: TreeSet,
    #[serde(default, deserialize_with = "unique_map")]
    graph_positions: BTreeMap<Id, BTreeMap<Id, [f32; 2]>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", deserialize_with = "unique_map")]
    interface_positions: BTreeMap<Id, [Option<[f32; 2]>; 2]>,
    #[serde(deserialize_with = "unique_map")]
    presets: BTreeMap<Id, ProjectPreset>,
    #[serde(deserialize_with = "unique_map")]
    resources: BTreeMap<Id, ResourceDescription>,
    #[serde(deserialize_with = "unique_map")]
    workspaces: BTreeMap<Id, Workspace>,
    active_workspace: Option<Id>,
    #[serde(default)]
    render_tree: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    editor_tree: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    formula_preset: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scene: Option<ProjectScene>,
}

#[derive(Serialize, Deserialize)]
struct ResourceDescription {
    kind: ResourceKind,
    size: u64,
}

pub(super) fn open_project(path: &Path) -> Result<Project, Error> {
    let (mut reader, manifest, remaining) =
        read_manifest::<Manifest>(path, PROJECT_MAGIC, "project", PROJECT_VERSION)?;
    if resource_bytes(&manifest.resources)? != remaining {
        return Err(Error::InvalidDocument(
            "resource sizes do not match the container",
        ));
    }
    let mut resources = BTreeMap::new();
    // Resource entries follow UUID order and never become filesystem paths.
    for (id, description) in manifest.resources {
        let mut bytes = vec![0; description.size as usize];
        reader.read_exact(&mut bytes)?;
        resources.insert(
            id,
            Resource {
                kind: description.kind,
                bytes: bytes.into(),
            },
        );
    }
    check_end(&mut reader)?;
    let mut project = Project {
        id: manifest.id,
        name: manifest.name,
        trees: manifest.trees,
        graph_positions: manifest.graph_positions,
        interface_positions: manifest.interface_positions,
        presets: manifest.presets,
        resources,
        workspaces: manifest.workspaces,
        active_workspace: manifest.active_workspace,
        render_tree: manifest.render_tree,
        editor_tree: manifest.editor_tree,
        formula_preset: manifest.formula_preset,
        scene: manifest.scene,
    };
    project.validate()?;
    let mut upgraded = project.trees.clone();
    if super::reference_fields::upgrade_saved_menger(&mut upgraded)
        && super::validate_trees(&upgraded).is_empty()
    {
        project.trees = upgraded;
    }
    Ok(project)
}

pub(super) fn save_project(path: &Path, project: &Project) -> Result<(), Error> {
    save_project_file(path, project, true)
}

pub(super) fn save_new_project(path: &Path, project: &Project) -> Result<(), Error> {
    save_project_file(path, project, false)
}

fn save_project_file(path: &Path, project: &Project, replace: bool) -> Result<(), Error> {
    project.validate()?;
    let manifest = Manifest {
        app_version: Some(env!("CARGO_PKG_VERSION").into()),
        id: project.id,
        name: project.name.clone(),
        trees: project.trees.clone(),
        graph_positions: project.graph_positions.clone(),
        interface_positions: project.interface_positions.clone(),
        presets: project.presets.clone(),
        resources: project
            .resources
            .iter()
            .map(|(&id, resource)| {
                (
                    id,
                    ResourceDescription {
                        kind: resource.kind,
                        size: resource.bytes.len() as u64,
                    },
                )
            })
            .collect(),
        workspaces: project.workspaces.clone(),
        active_workspace: project.active_workspace,
        render_tree: project.render_tree,
        editor_tree: project.editor_tree,
        formula_preset: project.formula_preset.clone(),
        scene: project.scene.clone(),
    };
    let size = resource_bytes(&manifest.resources)?;
    write_container(path, PROJECT_MAGIC, PROJECT_VERSION, &manifest, size, replace, |writer| {
        for resource in project.resources.values() {
            writer.write_all(&resource.bytes)?;
        }
        Ok(())
    })
}

pub(super) fn open_library(path: &Path) -> Result<UserLibrary, Error> {
    let (mut reader, library, remaining) =
        read_manifest::<UserLibrary>(path, LIBRARY_MAGIC, "user library", LIBRARY_VERSION)?;
    if remaining != 0 {
        return Err(Error::InvalidDocument(
            "extra bytes after user library manifest",
        ));
    }
    check_end(&mut reader)?;
    library.validate()?;
    Ok(library)
}

pub(super) fn save_library(path: &Path, library: &UserLibrary) -> Result<(), Error> {
    library.validate()?;
    write_container(path, LIBRARY_MAGIC, LIBRARY_VERSION, library, 0, true, |_| Ok(()))
}

fn resource_bytes(resources: &BTreeMap<Id, ResourceDescription>) -> Result<u64, Error> {
    if resources.len() > MAX_RESOURCES
        || resources
            .values()
            .any(|item| item.size == 0 || item.size > MAX_RESOURCE_BYTES)
    {
        return Err(Error::InvalidDocument(
            "resource count or size exceeds container limits",
        ));
    }
    Ok(resources.values().map(|item| item.size).sum())
}

fn read_manifest<T: DeserializeOwned>(
    path: &Path,
    magic: [u8; 8],
    kind: &'static str,
    maximum_version: u32,
) -> Result<(BufReader<File>, T, u64), Error> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    if !(HEADER_BYTES..=MAX_PROJECT_BYTES).contains(&size) {
        return Err(Error::InvalidDocument("container size is out of bounds"));
    }
    let mut reader = BufReader::new(file);
    let mut header = [0; HEADER_BYTES as usize];
    reader.read_exact(&mut header)?;
    if header[..8] != magic {
        return Err(Error::InvalidDocument("unrecognized file signature"));
    }
    let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let manifest_size = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize;
    if manifest_size > MAX_MANIFEST || manifest_size as u64 > size - HEADER_BYTES {
        return Err(Error::InvalidDocument("invalid manifest size"));
    }
    let mut manifest = vec![0; manifest_size];
    reader.read_exact(&mut manifest)?;
    if !(1..=maximum_version).contains(&version) {
        return Err(Error::UnsupportedVersion { kind, version });
    }
    let decoded = serde_json::from_slice(&manifest)?;
    Ok((reader, decoded, size - HEADER_BYTES - manifest_size as u64))
}

fn check_end(reader: &mut impl Read) -> Result<(), Error> {
    if reader.read(&mut [0])? != 0 {
        return Err(Error::InvalidDocument("trailing container data"));
    }
    Ok(())
}

fn write_container(
    path: &Path,
    magic: [u8; 8],
    version: u32,
    manifest: &impl Serialize,
    tail_size: u64,
    replace: bool,
    write_tail: impl FnOnce(&mut BufWriter<&mut File>) -> io::Result<()>,
) -> Result<(), Error> {
    let mut manifest_bytes = Vec::new();
    serde_json::to_writer(BoundedManifest(&mut manifest_bytes), manifest)?;
    let size = HEADER_BYTES + manifest_bytes.len() as u64 + tail_size;
    if size > MAX_PROJECT_BYTES {
        return Err(Error::InvalidDocument("container exceeds the size limit"));
    }
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    {
        let mut writer = BufWriter::new(temporary.as_file_mut());
        writer.write_all(&magic)?;
        writer.write_all(&version.to_le_bytes())?;
        writer.write_all(&(manifest_bytes.len() as u32).to_le_bytes())?;
        writer.write_all(&manifest_bytes)?;
        write_tail(&mut writer)?;
        writer.flush()?;
    }
    if temporary.as_file().metadata()?.len() != size {
        return Err(Error::InvalidDocument(
            "written container size differs from the manifest",
        ));
    }
    temporary.as_file().sync_all()?;
    if replace {
        temporary.persist(path)
    } else {
        temporary.persist_noclobber(path)
    }
    .map_err(|error| error.error)?;
    Ok(())
}

struct BoundedManifest<'a>(&'a mut Vec<u8>);

impl Write for BoundedManifest<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_MANIFEST - self.0.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "manifest exceeds the size limit",
            ));
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn unique_map<'de, D, T>(deserializer: D) -> Result<BTreeMap<Id, T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Unique<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Unique<T> {
        type Value = BTreeMap<Id, T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a map with unique UUID keys")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut entries: M) -> Result<Self::Value, M::Error> {
            let mut values = BTreeMap::new();
            while let Some((key, value)) = entries.next_entry()? {
                if values.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate UUID key"));
                }
            }
            Ok(values)
        }
    }
    deserializer.deserialize_map(Unique(std::marker::PhantomData))
}

pub(super) fn read_asset(path: &Path, limit: u64) -> io::Result<Arc<[u8]>> {
    let file = File::open(path)?;
    if file.metadata()?.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "asset exceeds the size limit",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "asset exceeds the size limit",
        ));
    }
    Ok(bytes.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_write_preserves_existing_container() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("project.menger");
        let project = Project::new("Original");
        project.save(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        let result = write_container(&path, PROJECT_MAGIC, PROJECT_VERSION, &(), 8, true, |writer| {
            writer.write_all(b"partial")?;
            Err(io::Error::other("injected write error"))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(Project::open(path).unwrap(), project);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
