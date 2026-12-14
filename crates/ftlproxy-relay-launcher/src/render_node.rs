// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use ftlproxy_render_nodes::{FoundRenderNode, KernelDevices, RenderNodeRefused};
use nix::unistd::{Gid, Group};

use crate::launch_error::LaunchError;

#[derive(Clone, Debug)]
pub(crate) struct RenderNode {
    path: PathBuf,
    group: u32,
}

impl RenderNode {
    pub(crate) fn choose(
        kernel: &KernelDevices,
        given: Option<&Path>,
    ) -> Result<RenderNode, LaunchError> {
        match given {
            Some(path) => (kernel.render_node_at(path))
                .map(|found| RenderNode::from(&found))
                .map_err(LaunchError::RenderNodeRefused),
            None => (kernel.strongest_render_node())
                .map(|best| RenderNode::from(&best))
                .map_err(LaunchError::RenderNodeUnchosen),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn open_as_relay(&self) -> Result<File, RenderNodeUnopenable> {
        let opened = OpenOptions::new().read(true).write(true).open(&self.path);
        opened.map_err(|error| RenderNodeUnopenable {
            path: self.path.clone(),
            group: self.group,
            group_name: Group::from_gid(Gid::from_raw(self.group))
                .map(|group| group.map(|group| group.name)),
            error,
        })
    }

    pub(crate) fn group(&self) -> u32 {
        self.group
    }
}

impl From<&FoundRenderNode> for RenderNode {
    fn from(found: &FoundRenderNode) -> RenderNode {
        RenderNode {
            path: found.path().to_owned(),
            group: found.group(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct RenderNodeUnopenable {
    path: PathBuf,
    group: u32,
    group_name: nix::Result<Option<String>>,
    error: io::Error,
}

impl fmt::Display for RenderNodeUnopenable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (path, group) = (self.path.display(), self.group);
        match &self.group_name {
            Ok(Some(name)) => write!(
                f,
                "this user cannot open the render node {path}, which the group {name} owns"
            ),
            Ok(None) => write!(
                f,
                "this user cannot open the render node {path}, which the group with the id \
                 {group} owns, a group without a name on this machine"
            ),
            Err(errno) => write!(
                f,
                "this user cannot open the render node {path}, which the group with the id \
                 {group} owns, whose name cannot be looked up ({errno})"
            ),
        }
    }
}

impl Error for RenderNodeUnopenable {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

pub(crate) fn next_step_to_give(refused: &RenderNodeRefused) -> &'static str {
    match refused {
        RenderNodeRefused::Read { .. }
        | RenderNodeRefused::NotCharacterDevice(_)
        | RenderNodeRefused::NoKernelDevice(_)
        | RenderNodeRefused::NotRenderNode(_) => {
            "run the launcher again with --render-node set to a render node, such as \
             /dev/dri/by-path/pci-<address>-render, or without --render-node on a host with one \
             render node"
        }
        RenderNodeRefused::ReadSysfs { .. } => {
            "run the launcher where /sys is the sysfs of the running kernel and readable"
        }
        RenderNodeRefused::ReadKernelPath { .. } | RenderNodeRefused::NotAtKernelPath { .. } => {
            "run the launcher where /dev holds the nodes that the kernel creates, since systemd \
             and the relay take the render node by the path of its node"
        }
    }
}
