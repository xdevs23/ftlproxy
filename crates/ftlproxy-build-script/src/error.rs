// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::PathBuf;
use std::{fmt, io};

use ftlproxy_causes::NextStep;
use ftlproxy_out_dir::OutFileUnwritten;

#[derive(Debug)]
pub enum RegistrationsUnread {
    ReadManifest {
        path: PathBuf,
        source: io::Error,
    },
    ParseManifest {
        path: PathBuf,
        source: toml::de::Error,
    },
    CheckPath {
        path: PathBuf,
        source: io::Error,
    },
    NoWorkspace {
        crate_dir: PathBuf,
    },
    WorkspaceDependencyMissing {
        name: String,
        workspace_manifest: PathBuf,
    },
}

impl fmt::Display for RegistrationsUnread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegistrationsUnread::ReadManifest { path, .. } => {
                write!(f, "cannot read the manifest {}", path.display())
            }
            RegistrationsUnread::ParseManifest { path, .. } => {
                write!(f, "{} is not a manifest that cargo reads", path.display())
            }
            RegistrationsUnread::CheckPath { path, .. } => {
                write!(f, "cannot check whether {} exists", path.display())
            }
            RegistrationsUnread::NoWorkspace { crate_dir } => write!(
                f,
                "no directory above {} has a manifest with a [workspace] table",
                crate_dir.display()
            ),
            RegistrationsUnread::WorkspaceDependencyMissing {
                name,
                workspace_manifest,
            } => write!(
                f,
                "the dependency {name} inherits its entry from the workspace, and \
                 [workspace.dependencies] of {} has no entry {name}",
                workspace_manifest.display()
            ),
        }
    }
}

impl Error for RegistrationsUnread {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            RegistrationsUnread::ReadManifest { source, .. }
            | RegistrationsUnread::CheckPath { source, .. } => Some(source),
            RegistrationsUnread::ParseManifest { source, .. } => Some(source),
            RegistrationsUnread::NoWorkspace { .. }
            | RegistrationsUnread::WorkspaceDependencyMissing { .. } => None,
        }
    }
}

impl NextStep for RegistrationsUnread {
    fn next_step(&self) -> &'static str {
        match self {
            RegistrationsUnread::ReadManifest { .. } | RegistrationsUnread::CheckPath { .. } => {
                "make the sources of the workspace readable"
            }
            RegistrationsUnread::ParseManifest { .. } => {
                "correct the manifest where the parser error before this points"
            }
            RegistrationsUnread::NoWorkspace { .. } => {
                "give the directory of a crate that belongs to a cargo workspace"
            }
            RegistrationsUnread::WorkspaceDependencyMissing { .. } => {
                "add a path entry for the crate to [workspace.dependencies], or remove the \
                 dependency"
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum RegistrationsUnwritten {
    Unread(RegistrationsUnread),
    OutFile(OutFileUnwritten),
}

impl fmt::Display for RegistrationsUnwritten {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegistrationsUnwritten::Unread(error) => error.fmt(f),
            RegistrationsUnwritten::OutFile(error) => error.fmt(f),
        }
    }
}

impl Error for RegistrationsUnwritten {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            RegistrationsUnwritten::Unread(error) => error.source(),
            RegistrationsUnwritten::OutFile(error) => error.source(),
        }
    }
}

impl NextStep for RegistrationsUnwritten {
    fn next_step(&self) -> &'static str {
        match self {
            RegistrationsUnwritten::Unread(error) => error.next_step(),
            RegistrationsUnwritten::OutFile(error) => error.next_step(),
        }
    }
}

impl From<RegistrationsUnread> for RegistrationsUnwritten {
    fn from(error: RegistrationsUnread) -> Self {
        RegistrationsUnwritten::Unread(error)
    }
}

impl From<OutFileUnwritten> for RegistrationsUnwritten {
    fn from(error: OutFileUnwritten) -> Self {
        RegistrationsUnwritten::OutFile(error)
    }
}
