// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;

use ftlproxy_exec_local::LocalOpenError;
use ftlproxy_exec_transport::ConnectError;
use ftlproxy_host_driver::UnservedDriver;
use ftlproxy_wire::Errno;

use crate::Source;

#[derive(Debug)]
pub enum OpenError {
    InstallWake(io::Error),
    OpenNode {
        opened: Source,
        error: LocalOpenError,
    },
    Connect {
        opened: Source,
        error: ConnectError,
    },
    Identity {
        opened: Source,
        errno: Errno,
    },
    ReadSnapshot {
        opened: Source,
        error: io::Error,
    },
    PickVendor {
        opened: Source,
        error: UnservedDriver,
    },
    NoDirectResidency(Source),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::InstallWake(_) => {
                f.write_str("the handler of SIGUSR1 for the waits of the calls on a render node")
            }
            OpenError::OpenNode { opened, .. }
            | OpenError::Connect { opened, .. }
            | OpenError::ReadSnapshot { opened, .. }
            | OpenError::PickVendor { opened, .. } => opened.fmt(f),
            OpenError::Identity { opened, errno } => write!(
                f,
                "{opened} gives no identity of its device, with the error number {}",
                errno.get()
            ),
            OpenError::NoDirectResidency(opened) => {
                write!(f, "{opened} cannot run Direct residency")
            }
        }
    }
}

impl Error for OpenError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            OpenError::InstallWake(error) | OpenError::ReadSnapshot { error, .. } => Some(error),
            OpenError::OpenNode { error, .. } => Some(error),
            OpenError::Connect { error, .. } => Some(error),
            OpenError::PickVendor { error, .. } => Some(error),
            OpenError::Identity { .. } | OpenError::NoDirectResidency(_) => None,
        }
    }
}

impl OpenError {
    #[must_use]
    pub fn next_step(&self) -> &'static str {
        match self {
            OpenError::InstallWake(_) => {
                "check that nothing around this process, such as a sandbox, refuses it a handler for SIGUSR1"
            }
            OpenError::OpenNode { error, .. } => error.next_step(),
            OpenError::Connect { .. } => {
                "check that the host service listens at the address and that this machine reaches it"
            }
            OpenError::Identity { .. } => {
                "check that the device behind the executor is present and answers the request for its identity, which the error number tells apart"
            }
            OpenError::ReadSnapshot { .. } => {
                "check that the snapshot file exists and that this user may read it"
            }
            OpenError::PickVendor { .. } => {
                "use an executor whose device has a DRM driver that a vendor supports"
            }
            OpenError::NoDirectResidency(_) => {
                "use a render node of this machine as the executor, or leave out Direct residency"
            }
        }
    }
}
