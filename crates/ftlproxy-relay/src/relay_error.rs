// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;

use ftlproxy_exec::{DEVICE_UNANSWERED_NEXT_STEP, OpenError};
use ftlproxy_executor::{CallError, io_error};
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_inherited_fd::AdoptError;
use ftlproxy_log::LogIncomplete;
use ftlproxy_report::NextStep;
use ftlproxy_wire::Errno;

use crate::listener::ListenerError;

#[derive(Debug)]
pub(crate) enum RelayError<H> {
    Listener(ListenerError),
    DisplayListener(AdoptError),
    DisplayListenerConflict,
    DisplayLimitsWithoutListener,
    DisplaySocket(io::Error),
    CreateLog(io::Error),
    Open(OpenError),
    Identity(Errno),
    RegionSession(Errno),
    RegionCall(CallError),
    Region(RegionSizeError),
    Hook(H),
    Serve(io::Error),
    LogIncomplete(LogIncomplete),
}

impl<H> From<OpenError> for RelayError<H> {
    fn from(error: OpenError) -> RelayError<H> {
        RelayError::Open(error)
    }
}

impl<H> fmt::Display for RelayError<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RelayError::Listener(_) => f.write_str("the listening unix socket is not usable"),
            RelayError::DisplayListener(_) => f.write_str(
                "the display export file descriptor is not a listening seqpacket unix socket",
            ),
            RelayError::DisplayListenerConflict => f.write_str(
                "an inherited display export socket conflicts with --display-export-fd or \
                 --display-export-socket",
            ),
            RelayError::DisplayLimitsWithoutListener => f.write_str(
                "--display-max-exports and --display-max-bytes require a display export listener",
            ),
            RelayError::DisplaySocket(_) => {
                f.write_str("the display export socket cannot be bound")
            }
            RelayError::CreateLog(_) => f.write_str("the log does not open"),
            RelayError::Open(_) => f.write_str("the executor does not open"),
            RelayError::Identity(errno) => {
                write!(f, "the identity of the device: {}", io_error(*errno))
            }
            RelayError::RegionSession(errno) => write!(
                f,
                "no session for the shared memory region of the device: {}",
                io_error(*errno)
            ),
            RelayError::RegionCall(error) => write!(
                f,
                "the shared memory region of the device: {}",
                io_error(error.errno())
            ),
            RelayError::Region(_) => f.write_str("the shared memory region of the device"),
            RelayError::Hook(_) => f.write_str("a hook of the relay does not set up"),
            RelayError::Serve(_) => f.write_str("the device fails"),
            RelayError::LogIncomplete(incomplete) => fmt::Display::fmt(incomplete, f),
        }
    }
}

impl<H: Error + 'static> Error for RelayError<H> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            RelayError::Listener(error) => Some(error),
            RelayError::DisplayListener(error) => Some(error),
            RelayError::DisplaySocket(error)
            | RelayError::CreateLog(error)
            | RelayError::Serve(error) => Some(error),
            RelayError::Open(error) => Some(error),
            RelayError::Region(error) => Some(error),
            RelayError::Hook(error) => Some(error),
            RelayError::LogIncomplete(incomplete) => incomplete.source(),
            RelayError::DisplayListenerConflict
            | RelayError::DisplayLimitsWithoutListener
            | RelayError::Identity(_)
            | RelayError::RegionSession(_)
            | RelayError::RegionCall(_) => None,
        }
    }
}

impl<H: NextStep> NextStep for RelayError<H> {
    fn next_step(&self) -> &'static str {
        match self {
            RelayError::Listener(_) => {
                "run the relay with a listening unix socket as its standard input or via systemd \
                 socket activation, as the launcher passes it"
            }
            RelayError::DisplayListener(_) => {
                "pass an inherited listening AF_UNIX SOCK_SEQPACKET descriptor (>= 3) to \
                 --display-export-fd"
            }
            RelayError::DisplayListenerConflict => {
                "omit --display-export-fd and --display-export-socket when systemd passes the \
                 display export socket via LISTEN_FDS"
            }
            RelayError::DisplayLimitsWithoutListener => {
                "pass --display-export-fd, --display-export-socket, or an inherited seqpacket \
                 display export socket alongside display limit options"
            }
            RelayError::DisplaySocket(_) => {
                "check that the parent directory of --display-export-socket exists and is \
                 writable, and that no stale socket exists there"
            }
            RelayError::CreateLog(_) => "check that the log directory exists and is writable",
            RelayError::Open(error) => error.next_step(),
            RelayError::Identity(_)
            | RelayError::RegionSession(_)
            | RelayError::RegionCall(_)
            | RelayError::Region(_) => DEVICE_UNANSWERED_NEXT_STEP,
            RelayError::Hook(error) => error.next_step(),
            RelayError::Serve(_) => {
                "check the log of the QEMU of the VM for why it dropped the device"
            }
            RelayError::LogIncomplete(incomplete) => incomplete.next_step(),
        }
    }
}
