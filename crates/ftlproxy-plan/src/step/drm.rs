// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::ptr;

use ftlproxy_host_driver::call;
use ftlproxy_uapi::drm::{
    DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_DESTROY, DRM_IOCTL_SYNCOBJ_WAIT,
    DRM_SYNCOBJ_CREATE_SIGNALED, DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL, DrmSyncobjCreate,
    DrmSyncobjDestroy, DrmSyncobjWait,
};

use super::kmsg::{Kmsg, KmsgError, Reading};
use super::{Evidence, IoctlResult};
use crate::{DrmIoctls, IoctlCommand};

pub(super) fn syncobj(node: &Path) -> (Evidence, Vec<DrmFailure>) {
    match syncobj_handle(node) {
        Ok(handle) => (Evidence::Syncobj { handle }, Vec::new()),
        Err(error) => (Evidence::None, vec![DrmFailure::Syncobj(error)]),
    }
}

#[derive(Debug)]
pub(super) enum DrmFailure {
    Syncobj(SyncobjError),
    IoctlsNotFilled { driver: String },
    Ioctls(DrmIoctlsError),
    IoctlErrno { ioctl: String, errno: Option<i32> },
    IoctlNotLogged { ioctl: String },
}

impl fmt::Display for DrmFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DrmFailure::Syncobj(error) => error.fmt(f),
            DrmFailure::IoctlsNotFilled { driver } => {
                write!(
                    f,
                    "the ioctls of the DRM driver {driver:?} were not filled in"
                )
            }
            DrmFailure::Ioctls(error) => error.fmt(f),
            DrmFailure::IoctlErrno { ioctl, errno } => {
                write!(f, "{ioctl} ended with errno {errno:?}")
            }
            DrmFailure::IoctlNotLogged { ioctl } => write!(f, "the DRM core did not log {ioctl}"),
        }
    }
}

impl Error for DrmFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DrmFailure::Syncobj(error) => error.source(),
            DrmFailure::Ioctls(error) => error.source(),
            DrmFailure::IoctlsNotFilled { .. }
            | DrmFailure::IoctlErrno { .. }
            | DrmFailure::IoctlNotLogged { .. } => None,
        }
    }
}

fn syncobj_handle(node: &Path) -> Result<u32, SyncobjError> {
    let file = open(node).map_err(|error| SyncobjError::Open {
        node: node.to_owned(),
        error,
    })?;
    let failed = |ioctl: &'static str| move |error| SyncobjError::Ioctl { ioctl, error };
    let mut create = DrmSyncobjCreate {
        flags: DRM_SYNCOBJ_CREATE_SIGNALED,
        ..Default::default()
    };
    ioctl(&file, DRM_IOCTL_SYNCOBJ_CREATE, &mut create).map_err(failed("SYNCOBJ_CREATE"))?;
    let mut wait = DrmSyncobjWait {
        handles: ptr::from_ref(&create.handle).addr() as u64,
        count_handles: 1,
        flags: DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL,
        ..Default::default()
    };
    ioctl(&file, DRM_IOCTL_SYNCOBJ_WAIT, &mut wait).map_err(failed("SYNCOBJ_WAIT"))?;
    let mut destroy = DrmSyncobjDestroy {
        handle: create.handle,
        ..Default::default()
    };
    ioctl(&file, DRM_IOCTL_SYNCOBJ_DESTROY, &mut destroy).map_err(failed("SYNCOBJ_DESTROY"))?;
    Ok(create.handle)
}

#[derive(Debug)]
pub(super) enum SyncobjError {
    Open {
        node: PathBuf,
        error: io::Error,
    },
    Ioctl {
        ioctl: &'static str,
        error: io::Error,
    },
}

impl fmt::Display for SyncobjError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncobjError::Open { node, .. } => write!(f, "{} does not open", node.display()),
            SyncobjError::Ioctl { ioctl, .. } => write!(f, "{ioctl} fails"),
        }
    }
}

impl Error for SyncobjError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            SyncobjError::Open { error, .. } | SyncobjError::Ioctl { error, .. } => Some(error),
        }
    }
}

const DRM_DEBUG: &str = "/sys/module/drm/parameters/debug";

pub(super) fn drm_ioctls(expected: &DrmIoctls) -> (Evidence, Vec<DrmFailure>) {
    let Some(commands) = &expected.commands else {
        let driver = expected.driver.clone();
        return (Evidence::None, vec![DrmFailure::IoctlsNotFilled { driver }]);
    };
    match issue_drm_ioctls(&expected.node, commands) {
        Ok((mut results, logged)) => {
            let mut failures = Vec::new();
            for result in &mut results {
                let suffix = format!(" {}", result.name);
                result.reached = logged.iter().any(|line| line.ends_with(&suffix));
                if result.errno != Some(expected.errno) {
                    failures.push(DrmFailure::IoctlErrno {
                        ioctl: result.name.clone(),
                        errno: result.errno,
                    });
                }
                if !result.reached {
                    failures.push(DrmFailure::IoctlNotLogged {
                        ioctl: result.name.clone(),
                    });
                }
            }
            (Evidence::DrmIoctls(results), failures)
        }
        Err(error) => (Evidence::None, vec![DrmFailure::Ioctls(error)]),
    }
}

fn issue_drm_ioctls(
    node: &Path,
    commands: &[IoctlCommand],
) -> Result<(Vec<IoctlResult>, Vec<String>), DrmIoctlsError> {
    let file = open(node).map_err(|error| DrmIoctlsError::Open {
        node: node.to_owned(),
        error,
    })?;
    let mut kmsg = Kmsg::from_end(Reading::Ends)?;
    let before = fs::read_to_string(DRM_DEBUG).map_err(DrmIoctlsError::ReadDebug)?;
    fs::write(DRM_DEBUG, "1").map_err(DrmIoctlsError::WriteDebug)?;
    let results = commands
        .iter()
        .map(|command| {
            let mut argument = vec![0u8; ftlproxy_uapi::ioc_size(command.cmd)];
            IoctlResult {
                name: command.name.clone(),
                errno: ioctl(&file, command.cmd, argument.as_mut_slice())
                    .err()
                    .and_then(|error| error.raw_os_error()),
                reached: false,
            }
        })
        .collect();
    fs::write(DRM_DEBUG, before.trim()).map_err(DrmIoctlsError::WriteDebug)?;
    let mut messages = Vec::new();
    while let Some(message) = kmsg.next()? {
        messages.push(message);
    }
    Ok((results, messages))
}

#[derive(Debug)]
pub(super) enum DrmIoctlsError {
    Open { node: PathBuf, error: io::Error },
    Kmsg(KmsgError),
    ReadDebug(io::Error),
    WriteDebug(io::Error),
}

impl From<KmsgError> for DrmIoctlsError {
    fn from(error: KmsgError) -> DrmIoctlsError {
        DrmIoctlsError::Kmsg(error)
    }
}

impl fmt::Display for DrmIoctlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DrmIoctlsError::Open { node, .. } => write!(f, "{} does not open", node.display()),
            DrmIoctlsError::Kmsg(error) => error.fmt(f),
            DrmIoctlsError::ReadDebug(_) => write!(f, "{DRM_DEBUG} cannot be read"),
            DrmIoctlsError::WriteDebug(_) => write!(f, "{DRM_DEBUG} cannot be written"),
        }
    }
}

impl Error for DrmIoctlsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DrmIoctlsError::Open { error, .. }
            | DrmIoctlsError::ReadDebug(error)
            | DrmIoctlsError::WriteDebug(error) => Some(error),
            DrmIoctlsError::Kmsg(error) => error.source(),
        }
    }
}

fn open(node: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open(node)
}

fn ioctl<T: ?Sized>(file: &File, cmd: u32, argument: &mut T) -> io::Result<()> {
    // SAFETY: the kernel reads and writes the argument within the size the command encodes,
    // which `call` checks against the size of `argument`, and checks each pointer inside the
    // argument itself.
    unsafe { call(&file.as_fd(), cmd, argument) }
        .map_err(|errno| io::Error::from_raw_os_error(errno.raw_os_error()))
}
