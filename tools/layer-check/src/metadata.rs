// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, HashSet};
use std::error::Error as StdError;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::{fmt, fs, io};

use serde::Deserialize;
use serde::de::IgnoredAny;

#[cfg(test)]
mod tests;

const ROOT_MANIFEST: &str = "Cargo.toml";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Normal,
    Build,
    Dev,
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Normal => "normal",
            Self::Build => "build",
            Self::Dev => "dev",
        })
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum DeclaredKind {
    Build,
    Dev,
}

impl From<Option<DeclaredKind>> for Kind {
    fn from(declared: Option<DeclaredKind>) -> Self {
        match declared {
            None => Self::Normal,
            Some(DeclaredKind::Build) => Self::Build,
            Some(DeclaredKind::Dev) => Self::Dev,
        }
    }
}

#[derive(Deserialize)]
struct Metadata {
    workspace_root: PathBuf,
    packages: Vec<Package>,
}

impl Metadata {
    fn parse(json: &[u8]) -> Result<Self, Error> {
        serde_json::from_slice(json).map_err(Error::Parse)
    }
}

#[derive(Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Target {
    kind: Vec<TargetKind>,
    src_path: PathBuf,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum TargetKind {
    Lib,
    Bin,
    #[serde(other)]
    Other,
}

impl Target {
    fn ships(&self) -> bool {
        self.kind
            .iter()
            .any(|&kind| matches!(kind, TargetKind::Lib | TargetKind::Bin))
    }
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    kind: Option<DeclaredKind>,
}

#[derive(Deserialize)]
struct Manifest {
    workspace: ManifestWorkspace,
}

#[derive(Deserialize)]
struct ManifestWorkspace {
    #[serde(default)]
    dependencies: BTreeMap<String, WorkspaceDependency>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WorkspaceDependency {
    Path { path: PathBuf },
    Requirement(IgnoredAny),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Edge {
    pub(crate) dependent: String,
    pub(crate) dependency: String,
    pub(crate) kinds: HashSet<Kind>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Crate {
    pub(crate) directory: PathBuf,
    pub(crate) roots: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Workspace {
    pub(crate) crates: BTreeMap<String, Crate>,
    pub(crate) path_entries: BTreeMap<String, PathBuf>,
    pub(crate) edges: Vec<Edge>,
}

impl Workspace {
    pub(crate) fn read() -> Result<Self, Error> {
        let output = Command::new("cargo")
            .args(["metadata", "--no-deps", "--format-version", "1"])
            .stderr(Stdio::inherit())
            .output()
            .map_err(Error::Start)?;
        if !output.status.success() {
            return Err(Error::Failed(output.status));
        }
        let metadata = Metadata::parse(&output.stdout)?;
        let path = metadata.workspace_root.join(ROOT_MANIFEST);
        let manifest =
            fs::read_to_string(&path).map_err(|source| Error::ReadManifest { path, source })?;
        Self::new(&metadata, &manifest)
    }

    fn new(metadata: &Metadata, manifest: &str) -> Result<Self, Error> {
        let manifest: Manifest = toml::from_str(manifest).map_err(Error::ParseManifest)?;
        let path_entries = manifest
            .workspace
            .dependencies
            .into_iter()
            .filter_map(|(name, entry)| match entry {
                WorkspaceDependency::Path { path } => {
                    Some((name, metadata.workspace_root.join(path)))
                }
                WorkspaceDependency::Requirement(_) => None,
            })
            .collect();
        let crates = metadata
            .packages
            .iter()
            .map(|package| Ok((package.name.clone(), Crate::try_from(package)?)))
            .collect::<Result<BTreeMap<_, _>, Error>>()?;
        let mut kinds: BTreeMap<(&str, &str), HashSet<Kind>> = BTreeMap::new();
        for package in &metadata.packages {
            for dependency in &package.dependencies {
                let enables_a_feature_for_its_own_tests = dependency.name == package.name;
                if !enables_a_feature_for_its_own_tests && crates.contains_key(&dependency.name) {
                    kinds
                        .entry((&package.name, &dependency.name))
                        .or_default()
                        .extend([Kind::from(dependency.kind)]);
                }
            }
        }
        let edges = kinds
            .into_iter()
            .map(|((dependent, dependency), kinds)| Edge {
                dependent: dependent.to_owned(),
                dependency: dependency.to_owned(),
                kinds,
            })
            .collect();
        Ok(Self {
            crates,
            path_entries,
            edges,
        })
    }
}

impl TryFrom<&Package> for Crate {
    type Error = Error;

    fn try_from(package: &Package) -> Result<Self, Error> {
        let directory = package
            .manifest_path
            .parent()
            .ok_or_else(|| Error::NoDirectory {
                manifest: package.manifest_path.clone(),
            })?;
        Ok(Self {
            directory: directory.to_owned(),
            roots: package
                .targets
                .iter()
                .filter(|target| target.ships())
                .map(|target| target.src_path.clone())
                .collect(),
        })
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Start(io::Error),
    Failed(ExitStatus),
    Parse(serde_json::Error),
    ReadManifest { path: PathBuf, source: io::Error },
    ParseManifest(toml::de::Error),
    NoDirectory { manifest: PathBuf },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start(source) => write!(
                formatter,
                "cargo cannot be started: {source}. Install cargo, or run the check in the \
                 development shell."
            ),
            Self::Failed(status) => write!(
                formatter,
                "`cargo metadata` failed with {status}. Run the check in the root directory of \
                 the workspace, and correct the error that cargo printed."
            ),
            Self::Parse(source) => write!(
                formatter,
                "The output of `cargo metadata` is not the JSON of format version 1: {source}. \
                 Use a release of cargo that supports `--format-version 1`."
            ),
            Self::ReadManifest { path, source } => write!(
                formatter,
                "{} cannot be read: {source}. Make the root manifest of the workspace readable.",
                path.display()
            ),
            Self::ParseManifest(source) => write!(
                formatter,
                "{ROOT_MANIFEST} is not a manifest of a workspace that the check can read: {source}"
            ),
            Self::NoDirectory { manifest } => write!(
                formatter,
                "The manifest {} has no directory, so the sources of its crate cannot be found. \
                 Use a release of cargo that gives the absolute path of each manifest.",
                manifest.display()
            ),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Start(source) | Self::ReadManifest { source, .. } => Some(source),
            Self::Failed(_) | Self::NoDirectory { .. } => None,
            Self::Parse(source) => Some(source),
            Self::ParseManifest(source) => Some(source),
        }
    }
}
