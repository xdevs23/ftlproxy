// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

#[derive(Debug)]
pub enum RenderNodeRefused {
    Read {
        path: PathBuf,
        error: io::Error,
    },
    NotCharacterDevice(PathBuf),
    NoKernelDevice(PathBuf),
    ReadSysfs {
        path: PathBuf,
        error: io::Error,
    },
    NotRenderNode(PathBuf),
    ReadKernelPath {
        path: PathBuf,
        kernel_path: PathBuf,
        error: io::Error,
    },
    NotAtKernelPath {
        path: PathBuf,
        kernel_path: PathBuf,
    },
}

impl fmt::Display for RenderNodeRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderNodeRefused::Read { path, .. } => {
                write!(f, "the render node {} cannot be read", path.display())
            }
            RenderNodeRefused::NotCharacterDevice(path) => {
                write!(f, "{} is not a character device", path.display())
            }
            RenderNodeRefused::NoKernelDevice(path) => write!(
                f,
                "the kernel describes no device under /sys/dev/char for the character device {}",
                path.display(),
            ),
            RenderNodeRefused::ReadSysfs { path, .. } => write!(
                f,
                "the entry under /sys/dev/char for the character device {} cannot be read, so \
                 whether it is a render node is unknown",
                path.display(),
            ),
            RenderNodeRefused::NotRenderNode(path) => {
                write!(f, "{} is not a render node of DRM", path.display())
            }
            RenderNodeRefused::ReadKernelPath {
                path, kernel_path, ..
            } => write!(
                f,
                "{path} is the render node whose node the kernel created at {kernel_path}, but \
                 {kernel_path} cannot be read",
                path = path.display(),
                kernel_path = kernel_path.display(),
            ),
            RenderNodeRefused::NotAtKernelPath { path, kernel_path } => write!(
                f,
                "{path} is the render node whose node the kernel created at {kernel_path}, but \
                 {kernel_path} on this machine is another device",
                path = path.display(),
                kernel_path = kernel_path.display(),
            ),
        }
    }
}

impl Error for RenderNodeRefused {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            RenderNodeRefused::Read { error, .. }
            | RenderNodeRefused::ReadSysfs { error, .. }
            | RenderNodeRefused::ReadKernelPath { error, .. } => Some(error),
            RenderNodeRefused::NotCharacterDevice(_)
            | RenderNodeRefused::NoKernelDevice(_)
            | RenderNodeRefused::NotRenderNode(_)
            | RenderNodeRefused::NotAtKernelPath { .. } => None,
        }
    }
}
