// SPDX-License-Identifier: GPL-3.0-only

use super::{
    model::Id,
    project::{Edit, Environment, Error, ProjectPreset, Resource, ResourceKind},
    storage,
};
use std::{
    collections::BTreeMap,
    io::{self, Cursor},
    path::Path,
    sync::Arc,
};

const MAX_PRESET_TEXT: u64 = 1024 * 1024;
const MAX_PREVIEW_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImportWarning {
    MissingHdri { original: String },
    InvalidHdri { original: String, message: String },
    InvalidPreview { message: String },
    InvalidName { message: String },
}

/// Prepared without changing the source preset or the project.
pub struct LegacyImport {
    pub preset: ProjectPreset,
    pub warnings: Vec<ImportWarning>,
    resources: BTreeMap<Id, Resource>,
}

impl LegacyImport {
    pub fn read(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let text = storage::read_asset(path, MAX_PRESET_TEXT)?;
        let text =
            std::str::from_utf8(&text).map_err(|error| Error::InvalidPreset(error.to_string()))?;
        let (legacy_values, hdri) =
            crate::legacy_preset::parse(text).map_err(Error::InvalidPreset)?;
        let mut warnings = Vec::new();
        let mut resources = BTreeMap::new();
        let fallback_name = || {
            path.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        let name = match storage::read_asset(&path.with_extension("name"), MAX_PRESET_TEXT) {
            Ok(bytes) => match std::str::from_utf8(&bytes) {
                Ok(name) if !name.trim().is_empty() => name.trim().to_owned(),
                Ok(_) => fallback_name(),
                Err(error) => {
                    warnings.push(ImportWarning::InvalidName {
                        message: error.to_string(),
                    });
                    fallback_name()
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => fallback_name(),
            Err(error) => {
                warnings.push(ImportWarning::InvalidName {
                    message: error.to_string(),
                });
                fallback_name()
            }
        };
        let preview = match storage::read_asset(&path.with_extension("png"), MAX_PREVIEW_BYTES) {
            Ok(bytes) => match image::codecs::png::PngDecoder::new(Cursor::new(bytes.as_ref())) {
                Ok(_) => Some(insert(&mut resources, ResourceKind::PreviewPng, bytes)),
                Err(error) => {
                    warnings.push(ImportWarning::InvalidPreview {
                        message: error.to_string(),
                    });
                    None
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                warnings.push(ImportWarning::InvalidPreview {
                    message: error.to_string(),
                });
                None
            }
        };
        let environment = match hdri {
            None => Environment::Uniform,
            Some(path) => {
                // The live legacy loader already resolves relative HDR paths from the working directory.
                let original = path.to_string_lossy().into_owned();
                match storage::read_asset(&path, storage::MAX_RESOURCE_BYTES) {
                    Ok(bytes) => {
                        match image::codecs::hdr::HdrDecoder::new(Cursor::new(bytes.as_ref())) {
                            Ok(_) => Environment::Embedded {
                                resource: insert(&mut resources, ResourceKind::RadianceHdr, bytes),
                            },
                            Err(error) => {
                                warnings.push(ImportWarning::InvalidHdri {
                                    original: original.clone(),
                                    message: error.to_string(),
                                });
                                Environment::Missing { original }
                            }
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        warnings.push(ImportWarning::MissingHdri {
                            original: original.clone(),
                        });
                        Environment::Missing { original }
                    }
                    Err(error) => {
                        warnings.push(ImportWarning::InvalidHdri {
                            original: original.clone(),
                            message: error.to_string(),
                        });
                        Environment::Missing { original }
                    }
                }
            }
        };
        Ok(Self {
            preset: ProjectPreset {
                id: Id::new_v4(),
                name,
                legacy_values,
                preview,
                environment,
                render_tree: None,
                scene_options: None,
            },
            warnings,
            resources,
        })
    }

    pub fn into_edit(self) -> Edit<'static> {
        Edit::AddPreset {
            preset: self.preset,
            resources: self.resources,
        }
    }
}

fn insert(resources: &mut BTreeMap<Id, Resource>, kind: ResourceKind, bytes: Arc<[u8]>) -> Id {
    let id = Id::new_v4();
    resources.insert(id, Resource { kind, bytes });
    id
}
