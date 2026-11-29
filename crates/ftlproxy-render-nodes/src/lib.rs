// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use nix::sys::stat::{major, minor};

pub use refused::RenderNodeRefused;

mod refused;

// `drm_sysfs_init`, `drm_devnode` and `drm_sysfs_minor_alloc` in drivers/gpu/drm/drm_sysfs.c of
// Linux v7.2.9, checked on 2026-11-24:
// <https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/tree/drivers/gpu/drm/drm_sysfs.c?h=v7.2.9>
const DRM_CLASS: &str = "drm";

const DRM_NODES: &str = "dri";

const RENDER_NODE_NAME_START: &str = "renderD";

// `dev_uevent` and `device_get_devnode` in drivers/base/core.c of Linux v7.2.9, checked on
// 2026-11-24:
// <https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/tree/drivers/base/core.c?h=v7.2.9>
const NODE_PATH_LINE_START: &str = "DEVNAME=";

// `pci_uevent` in drivers/pci/pci-driver.c of Linux v7.2.9, checked on 2026-11-24:
// <https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/tree/drivers/pci/pci-driver.c?h=v7.2.9>
const PCI_ADDRESS_LINE_START: &str = "PCI_SLOT_NAME=";

pub struct KernelDevices<'a> {
    pub sysfs: &'a Path,
    pub nodes: &'a Path,
}

impl KernelDevices<'_> {
    #[must_use]
    pub fn running() -> KernelDevices<'static> {
        KernelDevices {
            sysfs: Path::new("/sys"),
            nodes: Path::new("/dev"),
        }
    }

    /// # Errors
    ///
    /// Fails when sysfs has no entry for the device, or its entry cannot be read.
    pub fn render_node_path(&self, device: u64) -> io::Result<Option<PathBuf>> {
        let entry = self.char_device_entry(device);
        let class = fs::read_link(entry.join("subsystem"))?;
        let uevent = fs::read_to_string(entry.join("uevent"))?;
        Ok(uevent
            .lines()
            .find_map(|line| line.strip_prefix(NODE_PATH_LINE_START))
            .map(Path::new)
            .filter(|node| is_render_node(&class, node))
            .map(|node| self.nodes.join(node)))
    }

    /// # Errors
    ///
    /// Fails with [`RenderNodeRefused`].
    pub fn render_node_at(&self, path: &Path) -> Result<FoundRenderNode, RenderNodeRefused> {
        let given = fs::metadata(path).map_err(|error| RenderNodeRefused::Read {
            path: path.to_owned(),
            error,
        })?;
        if !given.file_type().is_char_device() {
            return Err(RenderNodeRefused::NotCharacterDevice(path.to_owned()));
        }
        let device = given.rdev();
        let sysfs_unread = |error: io::Error| match error.kind() {
            io::ErrorKind::NotFound => RenderNodeRefused::NoKernelDevice(path.to_owned()),
            _ => RenderNodeRefused::ReadSysfs {
                path: path.to_owned(),
                error,
            },
        };
        let kernel_path = (self.render_node_path(device).map_err(sysfs_unread)?)
            .ok_or_else(|| RenderNodeRefused::NotRenderNode(path.to_owned()))?;
        let node =
            fs::metadata(&kernel_path).map_err(|error| RenderNodeRefused::ReadKernelPath {
                path: path.to_owned(),
                kernel_path: kernel_path.clone(),
                error,
            })?;
        if node.rdev() != device {
            return Err(RenderNodeRefused::NotAtKernelPath {
                path: path.to_owned(),
                kernel_path,
            });
        }
        Ok(FoundRenderNode {
            path: kernel_path,
            group: node.gid(),
            pci_address: self.pci_address(device).map_err(sysfs_unread)?,
        })
    }

    fn pci_address(&self, device: u64) -> io::Result<Option<String>> {
        let uevent = match fs::read_to_string(self.char_device_entry(device).join("device/uevent"))
        {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            uevent => uevent?,
        };
        Ok(uevent
            .lines()
            .find_map(|line| line.strip_prefix(PCI_ADDRESS_LINE_START))
            .map(str::to_owned))
    }

    fn char_device_entry(&self, device: u64) -> PathBuf {
        self.sysfs
            .join(format!("dev/char/{}:{}", major(device), minor(device)))
    }

    fn drm_nodes(&self) -> PathBuf {
        self.nodes.join(DRM_NODES)
    }

    /// # Errors
    ///
    /// Fails when the render nodes cannot be listed, or when there is none or several.
    pub fn only_render_node(&self) -> Result<FoundRenderNode, RenderNodeUnchosen> {
        let dir = self.drm_nodes();
        match self.render_nodes() {
            Ok(nodes) => only_one(nodes, dir),
            Err(source) => Err(RenderNodeUnchosen::Unlisted { dir, source }),
        }
    }

    /// # Errors
    ///
    /// Fails when the directory or an entry of sysfs cannot be read.
    pub fn render_nodes(&self) -> io::Result<Vec<FoundRenderNode>> {
        let entries = match fs::read_dir(self.drm_nodes()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?,
        };
        let mut nodes = Vec::new();
        for entry in entries {
            let path = entry?.path();
            let metadata = fs::metadata(&path)?;
            let device = metadata
                .file_type()
                .is_char_device()
                .then(|| metadata.rdev());
            if let Some(device) = device
                && self.render_node_path(device)?.as_ref() == Some(&path)
            {
                nodes.push(FoundRenderNode {
                    path,
                    group: metadata.gid(),
                    pci_address: self.pci_address(device)?,
                });
            }
        }
        nodes.sort_by(|first, second| first.path.cmp(&second.path));
        Ok(nodes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundRenderNode {
    path: PathBuf,
    group: u32,
    pci_address: Option<String>,
}

impl FoundRenderNode {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn group(&self) -> u32 {
        self.group
    }
}

impl fmt::Display for FoundRenderNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.path.display())?;
        match &self.pci_address {
            Some(address) => write!(f, " (PCI {address})"),
            None => Ok(()),
        }
    }
}

fn only_one(
    nodes: Vec<FoundRenderNode>,
    dir: PathBuf,
) -> Result<FoundRenderNode, RenderNodeUnchosen> {
    let mut nodes = nodes.into_iter();
    match (nodes.next(), nodes.next()) {
        (Some(node), None) => Ok(node),
        (None, _) => Err(RenderNodeUnchosen::NoNode(dir)),
        (Some(first), Some(second)) => Err(RenderNodeUnchosen::SeveralNodes(
            [first, second].into_iter().chain(nodes).collect(),
        )),
    }
}

#[derive(Debug)]
pub enum RenderNodeUnchosen {
    Unlisted { dir: PathBuf, source: io::Error },
    NoNode(PathBuf),
    SeveralNodes(Vec<FoundRenderNode>),
}

impl fmt::Display for RenderNodeUnchosen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderNodeUnchosen::Unlisted { dir, .. } => {
                write!(f, "cannot list the render nodes in {}", dir.display())
            }
            RenderNodeUnchosen::NoNode(dir) => write!(
                f,
                "this machine does not have a render node in {}",
                dir.display()
            ),
            RenderNodeUnchosen::SeveralNodes(nodes) => {
                f.write_str("this machine has several render nodes:")?;
                nodes.iter().enumerate().try_for_each(|(index, node)| {
                    let separator = if index == 0 { " " } else { ", " };
                    write!(f, "{separator}{node}")
                })
            }
        }
    }
}

impl Error for RenderNodeUnchosen {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            RenderNodeUnchosen::Unlisted { source, .. } => Some(source),
            RenderNodeUnchosen::NoNode(_) | RenderNodeUnchosen::SeveralNodes(_) => None,
        }
    }
}

fn is_render_node(class: &Path, node: &Path) -> bool {
    class.ends_with(DRM_CLASS)
        && node
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(RENDER_NODE_NAME_START))
}

#[cfg(test)]
mod tests;
