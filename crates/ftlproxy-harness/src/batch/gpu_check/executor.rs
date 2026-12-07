// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::str::FromStr;

use ftlproxy_exec::Source;
use ftlproxy_executor::io_error;
use ftlproxy_plan::Identity;
use ftlproxy_vendors_host::Vendor;

use super::error::GpuCheckError;
use crate::batch::sources::BatchSources;

#[derive(Clone, Debug)]
pub(crate) enum HostExecutor {
    Node(PathBuf),
    Snapshot(PathBuf),
    Emulated(PathBuf),
}

impl HostExecutor {
    pub(super) fn source(&self) -> Source {
        match self {
            HostExecutor::Node(node) => Source::Node(node.clone()),
            HostExecutor::Snapshot(file) => Source::Snapshot(file.clone()),
            HostExecutor::Emulated(file) => Source::Emulated(file.clone()),
        }
    }

    pub(super) fn driver(&self, sources: &BatchSources) -> Result<String, GpuCheckError> {
        let source = (self.source().map_file(|file| sources.file(file)))
            .map_err(GpuCheckError::SnapshotNotInSources)?;
        let opened = (source.open(Vendor::from_drm_name, None))
            .map_err(|source| GpuCheckError::ExecutorUnopenable {
                executor: self.clone(),
                source,
            })?
            .executor;
        let device = opened
            .identity()
            .map_err(|errno| GpuCheckError::IdentityUnread {
                executor: self.clone(),
                source: io_error(errno),
            })?;
        Ok(Identity::of(&device).driver)
    }

    pub(super) fn check_openable(&self) -> Result<(), GpuCheckError> {
        match self {
            HostExecutor::Node(node) => (OpenOptions::new().read(true).write(true).open(node))
                .map(drop)
                .map_err(|source| GpuCheckError::NodeUnopenable {
                    node: node.clone(),
                    source,
                }),
            HostExecutor::Snapshot(_) | HostExecutor::Emulated(_) => Ok(()),
        }
    }
}

impl FromStr for HostExecutor {
    type Err = NotAHostExecutor;

    fn from_str(text: &str) -> Result<HostExecutor, NotAHostExecutor> {
        match text.parse() {
            Ok(Source::Node(node)) => Ok(HostExecutor::Node(node)),
            Ok(Source::Snapshot(file)) => Ok(HostExecutor::Snapshot(file)),
            Ok(Source::Emulated(file)) => Ok(HostExecutor::Emulated(file)),
            Ok(Source::Remote(_)) | Err(_) => Err(NotAHostExecutor(text.to_owned())),
        }
    }
}

impl fmt::Display for HostExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.source().fmt(f)
    }
}

#[derive(Debug)]
pub(crate) struct NotAHostExecutor(String);

impl fmt::Display for NotAHostExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is not an executor on this machine: give node:<render node>, snapshot:<file> or \
             emulated:<file>",
            self.0
        )
    }
}

impl Error for NotAHostExecutor {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_check_runs_on_a_render_node_or_a_snapshot_of_this_machine() {
        for text in [
            "node:/dev/dri/renderD128",
            "snapshot:tests/snapshots/small-vram.json",
            "emulated:tests/snapshots/small-vram.json",
        ] {
            assert_eq!(text.parse::<HostExecutor>().unwrap().to_string(), text);
        }
        assert!("vsock:2:7000".parse::<HostExecutor>().is_err());
        let missing = HostExecutor::Node("/nonexistent/renderD128".into());
        assert!(matches!(
            missing.check_openable(),
            Err(GpuCheckError::NodeUnopenable { .. })
        ));
    }
}
