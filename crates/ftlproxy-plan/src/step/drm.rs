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
use crate::{CallerSizedIoctl, DrmIoctls, IoctlCommand};

pub(super) fn syncobj(node: &Path) -> (Evidence, Vec<DrmFailure>) {
    match syncobj_handle(node) {
        Ok(handle) => (Evidence::Syncobj { handle }, Vec::new()),
        Err(error) => (Evidence::None, vec![DrmFailure::Syncobj(error)]),
    }
}

#[derive(Debug)]
pub(super) enum DrmFailure {
    Syncobj(SyncobjError),
    IoctlsNotFilled {
        driver: String,
    },
    Ioctls(DrmIoctlsError),
    IoctlErrno {
        ioctl: String,
        errno: Option<i32>,
    },
    IoctlNotLogged {
        ioctl: String,
    },
    NodeNotOpened(NodeOpenError),
    CallerSizedErrno {
        cmd: u32,
        errno: Option<i32>,
        expected: Option<i32>,
    },
    CallerSizedBytes {
        cmd: u32,
        after: Vec<u8>,
        expected: Vec<u8>,
    },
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
            DrmFailure::NodeNotOpened(error) => error.fmt(f),
            DrmFailure::CallerSizedErrno {
                cmd,
                errno,
                expected,
            } => write!(
                f,
                "the ioctl {cmd:#010x} {}, and the plan expects that it {}",
                Ending(*errno),
                Ending(*expected)
            ),
            DrmFailure::CallerSizedBytes {
                cmd,
                after,
                expected,
            } => write!(
                f,
                "the ioctl {cmd:#010x} leaves the argument bytes {after:?}, and the plan expects \
                 {expected:?}"
            ),
        }
    }
}

impl Error for DrmFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DrmFailure::Syncobj(error) => error.source(),
            DrmFailure::Ioctls(error) => error.source(),
            DrmFailure::NodeNotOpened(error) => error.source(),
            DrmFailure::IoctlsNotFilled { .. }
            | DrmFailure::IoctlErrno { .. }
            | DrmFailure::IoctlNotLogged { .. }
            | DrmFailure::CallerSizedErrno { .. }
            | DrmFailure::CallerSizedBytes { .. } => None,
        }
    }
}

struct Ending(Option<i32>);

impl fmt::Display for Ending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(errno) => write!(f, "fails with errno {errno}"),
            None => f.write_str("succeeds"),
        }
    }
}

fn syncobj_handle(node: &Path) -> Result<u32, SyncobjError> {
    let file = open(node).map_err(SyncobjError::Open)?;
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
    Open(NodeOpenError),
    Ioctl {
        ioctl: &'static str,
        error: io::Error,
    },
}

impl fmt::Display for SyncobjError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncobjError::Open(error) => error.fmt(f),
            SyncobjError::Ioctl { ioctl, .. } => write!(f, "{ioctl} fails"),
        }
    }
}

impl Error for SyncobjError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            SyncobjError::Open(error) => error.source(),
            SyncobjError::Ioctl { error, .. } => Some(error),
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
    let file = open(node).map_err(DrmIoctlsError::Open)?;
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
    Open(NodeOpenError),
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
            DrmIoctlsError::Open(error) => error.fmt(f),
            DrmIoctlsError::Kmsg(error) => error.fmt(f),
            DrmIoctlsError::ReadDebug(_) => write!(f, "{DRM_DEBUG} cannot be read"),
            DrmIoctlsError::WriteDebug(_) => write!(f, "{DRM_DEBUG} cannot be written"),
        }
    }
}

impl Error for DrmIoctlsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DrmIoctlsError::ReadDebug(error) | DrmIoctlsError::WriteDebug(error) => Some(error),
            DrmIoctlsError::Open(error) => error.source(),
            DrmIoctlsError::Kmsg(error) => error.source(),
        }
    }
}

pub(super) fn caller_sized_ioctl(expected: &CallerSizedIoctl) -> (Evidence, Vec<DrmFailure>) {
    let file = match open(&expected.node) {
        Ok(file) => file,
        Err(error) => return (Evidence::None, vec![DrmFailure::NodeNotOpened(error)]),
    };
    let cmd = expected.cmd();
    let mut after = expected.argument.clone();
    let errno = ioctl(&file, cmd, after.as_mut_slice())
        .err()
        .and_then(|error| error.raw_os_error());
    let ended = (errno != expected.errno).then_some(DrmFailure::CallerSizedErrno {
        cmd,
        errno,
        expected: expected.errno,
    });
    let left = (after != expected.after).then(|| DrmFailure::CallerSizedBytes {
        cmd,
        after: after.clone(),
        expected: expected.after.clone(),
    });
    let failures = ended.into_iter().chain(left).collect();
    (Evidence::CallerSizedIoctl { errno, after }, failures)
}

#[derive(Debug)]
pub(super) struct NodeOpenError {
    pub(super) node: PathBuf,
    pub(super) error: io::Error,
}

impl fmt::Display for NodeOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} does not open", self.node.display())
    }
}

impl Error for NodeOpenError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

fn open(node: &Path) -> Result<File, NodeOpenError> {
    let opened = OpenOptions::new().read(true).write(true).open(node);
    opened.map_err(|error| NodeOpenError {
        node: node.to_owned(),
        error,
    })
}

fn ioctl<T: ?Sized>(file: &File, cmd: u32, argument: &mut T) -> io::Result<()> {
    // SAFETY: the kernel reads and writes the argument within the size the command encodes,
    // which `call` checks against the size of `argument`, and checks each pointer inside the
    // argument itself.
    unsafe { call(&file.as_fd(), cmd, argument) }
        .map_err(|errno| io::Error::from_raw_os_error(errno.raw_os_error()))
}
