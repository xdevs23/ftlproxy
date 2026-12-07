// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

use ftlproxy_exec_local::LocalOpenError;
use ftlproxy_exec_transport::ServeError;
use ftlproxy_log::LogIncomplete;
use ftlproxy_render_nodes::RenderNodeUnchosen;
use ftlproxy_report::NextStep;

use crate::endpoint::Endpoint;

#[derive(Debug)]
pub(crate) enum HostdFailed {
    WakeHandlerNotInstalled(io::Error),
    SignalsUnhandled(io::Error),
    LogUncreated {
        dir: PathBuf,
        source: io::Error,
    },
    ListenerUnbound {
        endpoint: Endpoint,
        source: io::Error,
    },
    RenderUnchosen(RenderNodeUnchosen),
    RenderUnopened {
        render: PathBuf,
        source: LocalOpenError,
    },
    PciAddressUnresolved {
        render: PathBuf,
        source: io::Error,
    },
    ServingFailed(ServeError),
    LogIncomplete(LogIncomplete),
    SnapshotUncaptured {
        render: PathBuf,
        source: io::Error,
    },
    SnapshotUnwritten {
        out: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for HostdFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostdFailed::WakeHandlerNotInstalled(_) => {
                f.write_str("cannot install the handler of SIGUSR1")
            }
            HostdFailed::SignalsUnhandled(_) => {
                f.write_str("cannot install the handlers of SIGINT and SIGTERM")
            }
            HostdFailed::LogUncreated { dir, .. } => {
                write!(f, "cannot create the log in {}", dir.display())
            }
            HostdFailed::ListenerUnbound { endpoint, .. } => {
                write!(f, "cannot listen on {endpoint}")
            }
            HostdFailed::RenderUnchosen(_) => {
                f.write_str("cannot choose the render node without --render")
            }
            HostdFailed::RenderUnopened { render, .. } => {
                write!(f, "cannot open the executor of {}", render.display())
            }
            HostdFailed::PciAddressUnresolved { render, .. } => {
                write!(
                    f,
                    "cannot find the PCI address of the device of {}",
                    render.display()
                )
            }
            HostdFailed::ServingFailed(_) => f.write_str("cannot serve the executor protocol"),
            HostdFailed::LogIncomplete(incomplete) => fmt::Display::fmt(incomplete, f),
            HostdFailed::SnapshotUncaptured { render, .. } => {
                write!(f, "cannot capture the snapshot of {}", render.display())
            }
            HostdFailed::SnapshotUnwritten { out, .. } => {
                write!(f, "cannot write the snapshot {}", out.display())
            }
        }
    }
}

impl Error for HostdFailed {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            HostdFailed::WakeHandlerNotInstalled(source)
            | HostdFailed::SignalsUnhandled(source)
            | HostdFailed::LogUncreated { source, .. }
            | HostdFailed::ListenerUnbound { source, .. }
            | HostdFailed::PciAddressUnresolved { source, .. }
            | HostdFailed::SnapshotUncaptured { source, .. }
            | HostdFailed::SnapshotUnwritten { source, .. } => Some(source),
            HostdFailed::RenderUnchosen(source) => Some(source),
            HostdFailed::RenderUnopened { source, .. } => Some(source),
            HostdFailed::ServingFailed(source) => Some(source),
            HostdFailed::LogIncomplete(incomplete) => incomplete.source(),
        }
    }
}

impl NextStep for HostdFailed {
    fn next_step(&self) -> &'static str {
        match self {
            HostdFailed::WakeHandlerNotInstalled(_) | HostdFailed::SignalsUnhandled(_) => {
                "check that the service may install a signal handler"
            }
            HostdFailed::LogUncreated { .. } => {
                "check that the log directory and each directory above it can be created and written by the service"
            }
            HostdFailed::ListenerUnbound {
                endpoint: Endpoint::Tcp(_),
                ..
            } => {
                "check that no other process listens on the address, that the address belongs to an interface of this machine, and that the service may bind its port"
            }
            HostdFailed::ListenerUnbound {
                endpoint: Endpoint::Unix(_),
                ..
            } => {
                "check that no file exists at the path, such as a socket that a killed service left, and that its directory exists and is writable by the service"
            }
            HostdFailed::ListenerUnbound {
                endpoint: Endpoint::Vsock { .. },
                ..
            } => {
                "check that no other process listens on the port and that the vsock driver of the kernel is loaded"
            }
            HostdFailed::RenderUnchosen(RenderNodeUnchosen::SeveralNodes(_)) => {
                "give the render node of the GPU to serve with --render"
            }
            HostdFailed::RenderUnchosen(_) => {
                "check that the driver of the GPU is loaded and created a render node, or give one with --render"
            }
            HostdFailed::RenderUnopened { source, .. } => source.next_step(),
            HostdFailed::PciAddressUnresolved { .. } => {
                "check that the render node can still be opened and that sysfs describes it"
            }
            HostdFailed::ServingFailed(source) => source.next_step(),
            HostdFailed::LogIncomplete(incomplete) => incomplete.next_step(),
            HostdFailed::SnapshotUncaptured { .. } => {
                "check that the device answers its identity query and accepts a new session"
            }
            HostdFailed::SnapshotUnwritten { .. } => {
                "check that the directory of the snapshot file exists and is writable"
            }
        }
    }
}
