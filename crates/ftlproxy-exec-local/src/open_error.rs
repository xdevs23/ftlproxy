// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;

use ftlproxy_host_driver::UnservedDriver;
use ftlproxy_host_driver::character::CharacterFileUnknown;

#[derive(Debug)]
pub enum LocalOpenError {
    NodeUnopened(io::Error),
    VersionUnread(io::Error),
    DriverUnserved(UnservedDriver),
    DriverRejected(Box<CharacterFileUnknown>),
    GpuUnread(io::Error),
}

impl fmt::Display for LocalOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LocalOpenError::NodeUnopened(_) => "cannot open the render node",
            LocalOpenError::VersionUnread(_) => "cannot read the DRM version of the render node",
            LocalOpenError::DriverUnserved(_) => "the driver of the render node has no vendor",
            LocalOpenError::DriverRejected(_) => {
                "the kernel driver of the render node is not supported by this build"
            }
            LocalOpenError::GpuUnread(_) => "cannot read the id of the GPU of the render node",
        })
    }
}

impl Error for LocalOpenError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            LocalOpenError::NodeUnopened(source)
            | LocalOpenError::VersionUnread(source)
            | LocalOpenError::GpuUnread(source) => Some(source),
            LocalOpenError::DriverUnserved(source) => Some(source),
            LocalOpenError::DriverRejected(source) => Some(source.as_ref()),
        }
    }
}

impl LocalOpenError {
    #[must_use]
    pub fn next_step(&self) -> &'static str {
        match self {
            LocalOpenError::NodeUnopened(_) => {
                "check that the render node exists and that this user may open it"
            }
            LocalOpenError::VersionUnread(_) => {
                "check that the path is the render node of a GPU, such as /dev/dri/renderD128"
            }
            LocalOpenError::DriverUnserved(_) => {
                "use a render node whose DRM driver a vendor supports"
            }
            LocalOpenError::DriverRejected(unknown) => unknown.next_step(),
            LocalOpenError::GpuUnread(_) => {
                "check that the kernel driver of the render node is the release that this build knows"
            }
        }
    }
}
