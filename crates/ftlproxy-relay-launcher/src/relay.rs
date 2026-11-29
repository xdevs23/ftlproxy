// SPDX-License-Identifier: GPL-3.0-only

use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};

use ftlproxy_exec::Source;
use ftlproxy_residency::ResidencyKind;

use crate::launch_error::LaunchError;
use crate::render_node::RenderNode;

pub(crate) const RELAY_VARIABLE: &str = "FTLPROXY_RELAY";

pub(crate) struct RelayProgram {
    path: PathBuf,
    _held_as_root: File,
}

impl RelayProgram {
    pub(crate) fn hold() -> Result<RelayProgram, LaunchError> {
        let path = PathBuf::from(env::var_os(RELAY_VARIABLE).ok_or(LaunchError::RelayUnset)?);
        let file = File::open(&path).map_err(|error| LaunchError::OpenRelay {
            relay: path.clone(),
            error,
        })?;
        Ok(RelayProgram {
            path,
            _held_as_root: file,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn command_on(&self, render_node: &RenderNode) -> Vec<OsString> {
        let program = OsString::from(&self.path);
        [program]
            .into_iter()
            .chain(Self::arguments_on(render_node))
            .collect()
    }

    pub(crate) fn arguments_on(render_node: &RenderNode) -> [OsString; 4] {
        [
            "--executor".into(),
            Source::Node(render_node.path().into()).to_string().into(),
            "--residency".into(),
            ResidencyKind::Direct.to_string().into(),
        ]
    }
}
