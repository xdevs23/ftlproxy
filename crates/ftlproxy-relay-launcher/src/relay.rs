// SPDX-License-Identifier: GPL-3.0-only

use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};

use ftlproxy_exec::Source;
use ftlproxy_residency::ResidencyKind;

use crate::launch_error::LaunchError;
use crate::render_node::RenderNode;

pub(crate) const RELAY_VARIABLE: &str = "FTLPROXY_RELAY";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DisplayArgs {
    pub(crate) export_fd: Option<i32>,
    pub(crate) export_socket: Option<PathBuf>,
    pub(crate) max_exports: Option<NonZeroUsize>,
    pub(crate) max_bytes: Option<NonZeroU64>,
}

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

    pub(crate) fn command_on(
        &self,
        render_node: &RenderNode,
        display: &DisplayArgs,
    ) -> Vec<OsString> {
        let program = OsString::from(&self.path);
        [program]
            .into_iter()
            .chain(Self::arguments_on(render_node, display))
            .collect()
    }

    pub(crate) fn arguments_on(render_node: &RenderNode, display: &DisplayArgs) -> Vec<OsString> {
        let mut arguments = vec![
            OsString::from("--executor"),
            Source::Node(render_node.path().into()).to_string().into(),
            OsString::from("--residency"),
            ResidencyKind::Direct.to_string().into(),
        ];
        if let Some(fd) = display.export_fd {
            arguments.push(OsString::from("--display-export-fd"));
            arguments.push(fd.to_string().into());
        }
        if let Some(path) = &display.export_socket {
            arguments.push(OsString::from("--display-export-socket"));
            arguments.push(path.as_os_str().to_owned());
        }
        if let Some(max_exports) = display.max_exports {
            arguments.push(OsString::from("--display-max-exports"));
            arguments.push(max_exports.to_string().into());
        }
        if let Some(max_bytes) = display.max_bytes {
            arguments.push(OsString::from("--display-max-bytes"));
            arguments.push(max_bytes.to_string().into());
        }
        arguments
    }
}
