// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::RegistrationsUnread;

pub(crate) const MANIFEST: &str = "Cargo.toml";

#[derive(Deserialize)]
pub(crate) struct Manifest {
    #[serde(default)]
    pub(crate) dependencies: BTreeMap<String, Dependency>,
    workspace: Option<WorkspaceTable>,
}

#[derive(Deserialize)]
struct WorkspaceTable {
    #[serde(default)]
    dependencies: BTreeMap<String, Dependency>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Dependency {
    Detailed(DetailedDependency),
    Requirement(IgnoredAny),
}

#[derive(Deserialize)]
pub(crate) struct DetailedDependency {
    #[serde(default)]
    workspace: bool,
    path: Option<PathBuf>,
}

pub(crate) struct Workspace {
    pub(crate) manifest: PathBuf,
    directory: PathBuf,
    dependencies: BTreeMap<String, Dependency>,
}

impl Manifest {
    pub(crate) fn read(path: &Path) -> Result<Self, RegistrationsUnread> {
        let text =
            fs::read_to_string(path).map_err(|source| RegistrationsUnread::ReadManifest {
                path: path.to_owned(),
                source,
            })?;
        toml::from_str(&text).map_err(|source| RegistrationsUnread::ParseManifest {
            path: path.to_owned(),
            source,
        })
    }
}

impl Workspace {
    pub(crate) fn enclosing(crate_dir: &Path) -> Result<Self, RegistrationsUnread> {
        for directory in crate_dir.ancestors() {
            let manifest = directory.join(MANIFEST);
            if !path_exists(&manifest)? {
                continue;
            }
            if let Some(workspace) = Manifest::read(&manifest)?.workspace {
                return Ok(Self {
                    manifest,
                    directory: directory.to_owned(),
                    dependencies: workspace.dependencies,
                });
            }
        }
        Err(RegistrationsUnread::NoWorkspace {
            crate_dir: crate_dir.to_owned(),
        })
    }

    pub(crate) fn local_directory(
        &self,
        name: &str,
        dependency: &Dependency,
        crate_dir: &Path,
    ) -> Result<Option<PathBuf>, RegistrationsUnread> {
        match dependency {
            Dependency::Detailed(DetailedDependency {
                path: Some(path), ..
            }) => Ok(Some(crate_dir.join(path))),
            Dependency::Detailed(DetailedDependency {
                workspace: true, ..
            }) => match self.dependencies.get(name) {
                Some(Dependency::Detailed(DetailedDependency {
                    path: Some(path), ..
                })) => Ok(Some(self.directory.join(path))),
                Some(_) => Ok(None),
                None => Err(RegistrationsUnread::WorkspaceDependencyMissing {
                    name: name.to_owned(),
                    workspace_manifest: self.manifest.clone(),
                }),
            },
            Dependency::Requirement(_) | Dependency::Detailed(_) => Ok(None),
        }
    }
}

pub(crate) fn path_exists(path: &Path) -> Result<bool, RegistrationsUnread> {
    path.try_exists()
        .map_err(|source| RegistrationsUnread::CheckPath {
            path: path.to_owned(),
            source,
        })
}
