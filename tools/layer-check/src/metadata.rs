// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::error::Error as StdError;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::{fmt, fs, io};

use serde::Deserialize;
use serde::de::IgnoredAny;

#[cfg(test)]
mod tests;

const ROOT_MANIFEST: &str = "Cargo.toml";

/// The feature that Cargo turns on for a dependency unless it is listed with
/// `default-features = false`:
/// <https://doc.rust-lang.org/cargo/reference/features.html#the-default-feature>.
pub(crate) const DEFAULT_FEATURE: &str = "default";

/// The prefix of an entry of a feature list that turns on an optional dependency instead of a
/// feature: <https://doc.rust-lang.org/cargo/reference/features.html#optional-dependencies>.
const DEPENDENCY_PREFIX: &str = "dep:";

/// The suffix of the dependency in `dependency?/feature`, which turns on the feature only when the
/// dependency is on for another reason:
/// <https://doc.rust-lang.org/cargo/reference/features.html#dependency-features>.
const WEAK_DEPENDENCY_SUFFIX: char = '?';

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
    features: BTreeMap<String, Vec<String>>,
    metadata: Option<serde_json::Value>,
}

#[derive(Default, Deserialize)]
struct PackageMetadata {
    ftlproxy: Option<ProjectMetadata>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectMetadata {
    role: DeclaredRole,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum DeclaredRole {
    Test,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Shipped,
    Test,
}

impl From<Option<DeclaredRole>> for Role {
    fn from(declared: Option<DeclaredRole>) -> Self {
        match declared {
            None => Self::Shipped,
            Some(DeclaredRole::Test) => Self::Test,
        }
    }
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
    rename: Option<String>,
    kind: Option<DeclaredKind>,
    features: Vec<String>,
    uses_default_features: bool,
}

impl Dependency {
    fn key(&self) -> &str {
        self.rename.as_deref().unwrap_or(&self.name)
    }

    fn requested_features(&self) -> impl Iterator<Item = &str> {
        let default = self.uses_default_features.then_some(DEFAULT_FEATURE);
        self.features.iter().map(String::as_str).chain(default)
    }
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

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FeatureOf {
    pub(crate) crate_name: String,
    pub(crate) feature: String,
}

impl FeatureOf {
    pub(crate) fn new(crate_name: &str, feature: &str) -> Self {
        Self {
            crate_name: crate_name.to_owned(),
            feature: feature.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FeatureRequest {
    pub(crate) dependent: String,
    pub(crate) kind: Kind,
    pub(crate) features: BTreeSet<FeatureOf>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Crate {
    pub(crate) directory: PathBuf,
    pub(crate) roots: Vec<PathBuf>,
    pub(crate) role: Role,
    pub(crate) features: BTreeMap<String, BTreeSet<FeatureOf>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Workspace {
    pub(crate) crates: BTreeMap<String, Crate>,
    pub(crate) path_entries: BTreeMap<String, PathBuf>,
    pub(crate) edges: Vec<Edge>,
    pub(crate) feature_requests: Vec<FeatureRequest>,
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
        let feature_requests = feature_requests(&metadata.packages, &crates);
        Ok(Self {
            crates,
            path_entries,
            edges,
            feature_requests,
        })
    }
}

fn feature_requests(packages: &[Package], crates: &BTreeMap<String, Crate>) -> Vec<FeatureRequest> {
    packages
        .iter()
        .flat_map(|package| {
            package.dependencies.iter().filter_map(|dependency| {
                let declared = &crates.get(&dependency.name)?.features;
                let features: BTreeSet<FeatureOf> = (dependency.requested_features())
                    .filter(|feature| declared.contains_key(*feature))
                    .map(|feature| FeatureOf::new(&dependency.name, feature))
                    .collect();
                (!features.is_empty()).then(|| FeatureRequest {
                    dependent: package.name.clone(),
                    kind: Kind::from(dependency.kind),
                    features,
                })
            })
        })
        .collect()
}

impl Package {
    fn features_turned_on(&self) -> Result<BTreeMap<String, BTreeSet<FeatureOf>>, Error> {
        self.features
            .iter()
            .map(|(feature, entries)| {
                let turned_on = (entries.iter())
                    .filter_map(|entry| self.feature_of_entry(feature, entry).transpose())
                    .collect::<Result<_, Error>>()?;
                Ok((feature.clone(), turned_on))
            })
            .collect()
    }

    fn feature_of_entry(&self, feature: &str, entry: &str) -> Result<Option<FeatureOf>, Error> {
        if entry.starts_with(DEPENDENCY_PREFIX) {
            return Ok(None);
        }
        let Some((key, dependency_feature)) = entry.split_once('/') else {
            return Ok(Some(FeatureOf::new(&self.name, entry)));
        };
        let key = key.strip_suffix(WEAK_DEPENDENCY_SUFFIX).unwrap_or(key);
        let dependency = (self.dependencies.iter())
            .find(|dependency| dependency.key() == key)
            .ok_or_else(|| Error::UnknownFeatureDependency {
                package: self.name.clone(),
                feature: feature.to_owned(),
                entry: entry.to_owned(),
            })?;
        Ok(Some(FeatureOf::new(&dependency.name, dependency_feature)))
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
        let metadata = (package.metadata.clone())
            .map(serde_json::from_value::<PackageMetadata>)
            .transpose()
            .map_err(|source| Error::PackageMetadata {
                package: package.name.clone(),
                source,
            })?
            .unwrap_or_default();
        Ok(Self {
            directory: directory.to_owned(),
            roots: package
                .targets
                .iter()
                .filter(|target| target.ships())
                .map(|target| target.src_path.clone())
                .collect(),
            role: Role::from(metadata.ftlproxy.map(|project| project.role)),
            features: package.features_turned_on()?,
        })
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Start(io::Error),
    Failed(ExitStatus),
    Parse(serde_json::Error),
    ReadManifest {
        path: PathBuf,
        source: io::Error,
    },
    ParseManifest(toml::de::Error),
    NoDirectory {
        manifest: PathBuf,
    },
    PackageMetadata {
        package: String,
        source: serde_json::Error,
    },
    UnknownFeatureDependency {
        package: String,
        feature: String,
        entry: String,
    },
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
            Self::PackageMetadata { package, source } => write!(
                formatter,
                "[package.metadata.ftlproxy] of {package} is not a table with the one key role, \
                 whose value is \"test\": {source}. Correct the table, or remove it from a crate \
                 that ships."
            ),
            Self::UnknownFeatureDependency {
                package,
                feature,
                entry,
            } => write!(
                formatter,
                "The feature {feature} of {package} turns on {entry:?}, but {package} has no \
                 dependency of that name. Use a release of cargo that reports the dependencies of \
                 each package."
            ),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Start(source) | Self::ReadManifest { source, .. } => Some(source),
            Self::Failed(_) | Self::NoDirectory { .. } | Self::UnknownFeatureDependency { .. } => {
                None
            }
            Self::Parse(source) | Self::PackageMetadata { source, .. } => Some(source),
            Self::ParseManifest(source) => Some(source),
        }
    }
}
