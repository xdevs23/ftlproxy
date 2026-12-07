// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;

use ftlproxy_wire::{EXECUTOR_PROTOCOL_VERSION, Errno};

#[derive(Debug)]
pub enum ConnectError {
    Runtime(io::Error),
    Connect(io::Error),
    OtherProtocolVersion,
    Hello(Errno),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::Runtime(_) => f.write_str("cannot start async client runtime"),
            ConnectError::Connect(_) => f.write_str("the connection to the host service"),
            ConnectError::OtherProtocolVersion => write!(
                f,
                "the host service uses another version of the executor protocol than \
                 {EXECUTOR_PROTOCOL_VERSION}"
            ),
            ConnectError::Hello(errno) => write!(
                f,
                "the host service fails the Hello of the control stream with the error number {}",
                errno.get()
            ),
        }
    }
}

impl Error for ConnectError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ConnectError::Runtime(error) | ConnectError::Connect(error) => Some(error),
            ConnectError::OtherProtocolVersion | ConnectError::Hello(_) => None,
        }
    }
}

impl ConnectError {
    #[must_use]
    pub fn next_step(&self) -> &'static str {
        match self {
            ConnectError::Runtime(_) => "check thread limits for this process and retry",
            ConnectError::Connect(_) => {
                "check that the host service listens at the address and that this machine reaches it"
            }
            ConnectError::OtherProtocolVersion => {
                "run a host service and an executor of the same version"
            }
            ConnectError::Hello(_) => {
                "check the device of the host service, which the error number tells apart"
            }
        }
    }
}
