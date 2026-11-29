// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

use ftlproxy_report::NextStep;

#[derive(Debug)]
pub(crate) enum TestRelayError {
    BindHelloSocket { path: PathBuf, error: io::Error },
    StartReleases(io::Error),
    ReadReleases(io::Error),
    StopReleases(io::Error),
    ConnectHoldPeer { socket: PathBuf, error: io::Error },
    DuplicateHoldPeer(io::Error),
}

impl fmt::Display for TestRelayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TestRelayError::BindHelloSocket { path, .. } => {
                write!(f, "cannot bind {}", path.display())
            }
            TestRelayError::StartReleases(_) => {
                f.write_str("cannot start the thread of the Hello releases")
            }
            TestRelayError::ReadReleases(_) => f.write_str("the Hello releases stopped"),
            TestRelayError::StopReleases(_) => {
                f.write_str("cannot stop the thread of the Hello releases")
            }
            TestRelayError::ConnectHoldPeer { socket, .. } => {
                write!(f, "cannot connect to {}", socket.display())
            }
            TestRelayError::DuplicateHoldPeer(_) => {
                f.write_str("cannot read from the peer that releases the delayed calls")
            }
        }
    }
}

impl Error for TestRelayError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            TestRelayError::BindHelloSocket { error, .. }
            | TestRelayError::ConnectHoldPeer { error, .. }
            | TestRelayError::StartReleases(error)
            | TestRelayError::ReadReleases(error)
            | TestRelayError::StopReleases(error)
            | TestRelayError::DuplicateHoldPeer(error) => Some(error),
        }
    }
}

impl NextStep for TestRelayError {
    fn next_step(&self) -> &'static str {
        match self {
            TestRelayError::BindHelloSocket { .. } => {
                "check that the directory of --delay-hello exists and is writable, and that no file of that name is left"
            }
            TestRelayError::StartReleases(_)
            | TestRelayError::ReadReleases(_)
            | TestRelayError::StopReleases(_) => {
                "check the limits of threads and memory of the test, then run it again"
            }
            TestRelayError::ConnectHoldPeer { .. } => {
                "check that the peer of --hold-socket listens before the relay starts"
            }
            TestRelayError::DuplicateHoldPeer(_) => {
                "check that the peer of --hold-socket is a connected socket and the test has file descriptors left"
            }
        }
    }
}
