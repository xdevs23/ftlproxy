// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::PathBuf;
use std::{fmt, io};

use cargo_lock::{Dependency, Name};
use ftlproxy_causes::NextStep;

#[derive(Debug)]
pub(crate) enum NotOneMatch {
    Missing,
    Ambiguous,
}

#[derive(Debug)]
pub(crate) enum ClosureError {
    Usage,
    ReadRequest {
        path: PathBuf,
        source: io::Error,
    },
    ParseRequest {
        path: PathBuf,
        source: toml::de::Error,
    },
    ReadLock {
        path: PathBuf,
        source: cargo_lock::Error,
    },
    Package {
        name: Name,
        reason: NotOneMatch,
    },
    Dependency {
        package: Name,
        dependency: Name,
        reason: NotOneMatch,
    },
    DependencyWithoutPackage(Box<Dependency>),
    WriteLock {
        path: PathBuf,
        source: io::Error,
    },
    SerializeVersions(toml::ser::Error),
    WriteVersions {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for ClosureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => write!(
                f,
                "the program takes two arguments, the request and the output directory"
            ),
            Self::ReadRequest { path, .. } => {
                write!(f, "cannot read the request {}", path.display())
            }
            Self::ParseRequest { path, .. } => {
                write!(f, "{} is not a valid request", path.display())
            }
            Self::ReadLock { path, .. } => {
                write!(f, "cannot read the lock file {}", path.display())
            }
            Self::Package {
                name,
                reason: NotOneMatch::Missing,
            } => write!(f, "the lock file has no package named {name}"),
            Self::Package {
                name,
                reason: NotOneMatch::Ambiguous,
            } => write!(f, "the lock file has several packages named {name}"),
            Self::Dependency {
                package,
                dependency,
                reason: NotOneMatch::Missing,
            } => write!(
                f,
                "the package {package} of the lock file has no dependency named {dependency}"
            ),
            Self::Dependency {
                package,
                dependency,
                reason: NotOneMatch::Ambiguous,
            } => write!(
                f,
                "the package {package} of the lock file has several dependencies named \
                 {dependency}"
            ),
            Self::DependencyWithoutPackage(dependency) => write!(
                f,
                "the lock file has no package for the dependency {dependency}"
            ),
            Self::WriteLock { path, .. } => {
                write!(f, "cannot write the lock file {}", path.display())
            }
            Self::SerializeVersions(_) => write!(
                f,
                "cannot write the versions of the requested dependencies as TOML"
            ),
            Self::WriteVersions { path, .. } => {
                write!(f, "cannot write the versions file {}", path.display())
            }
        }
    }
}

impl Error for ClosureError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::ReadRequest { source, .. }
            | Self::WriteLock { source, .. }
            | Self::WriteVersions { source, .. } => Some(source),
            Self::ParseRequest { source, .. } => Some(source),
            Self::ReadLock { source, .. } => Some(source),
            Self::SerializeVersions(source) => Some(source),
            Self::Usage
            | Self::Package { .. }
            | Self::Dependency { .. }
            | Self::DependencyWithoutPackage(_) => None,
        }
    }
}

impl NextStep for ClosureError {
    fn next_step(&self) -> &'static str {
        match self {
            Self::Usage => {
                "run it as `ftlproxy-lock-closure <request> <output directory>`, as \
                 nix/areas/kbuild.nix does"
            }
            Self::ReadRequest { .. } => {
                "pass the request that kbuildLockRequest in nix/areas/kbuild.nix writes"
            }
            Self::ParseRequest { .. } => {
                "correct kbuildLockRequest in nix/areas/kbuild.nix, so that it writes lock-file and \
                 dependencies, each dependency with package and path, and no other key"
            }
            Self::ReadLock { .. }
            | Self::DependencyWithoutPackage(_)
            | Self::Dependency {
                reason: NotOneMatch::Missing,
                ..
            } => {
                "run `cargo metadata --format-version 1 > /dev/null` at the root of the repository, \
                 which writes the workspace Cargo.lock again from the manifests, and commit the \
                 lock file that it writes"
            }
            Self::Package {
                reason: NotOneMatch::Missing,
                ..
            } => {
                "correct the crate names of kbuildRoots in nix/areas/kbuild.nix to crates of the \
                 workspace"
            }
            Self::Package {
                reason: NotOneMatch::Ambiguous,
                ..
            } => {
                "rename the crate of kbuildRoots in nix/areas/kbuild.nix, so that no other package \
                 of the workspace Cargo.lock has its name"
            }
            Self::Dependency {
                reason: NotOneMatch::Ambiguous,
                ..
            } => {
                "make the manifest of the package depend on one version of the dependency, so that \
                 the lock file lists it once among the dependencies of the package"
            }
            Self::WriteLock { .. } | Self::WriteVersions { .. } => {
                "pass an output directory that exists and that the program can write into"
            }
            Self::SerializeVersions(_) => "report the error as a defect in ftlproxy-lock-closure",
        }
    }
}
