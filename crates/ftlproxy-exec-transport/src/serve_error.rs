// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;

use crate::address::Address;

#[derive(Debug)]
pub enum ServeError {
    Runtime(io::Error),
    Register { listener: Address, error: io::Error },
    Broken { listener: Address, error: io::Error },
    DescriptorsExhausted { listener: Address, error: io::Error },
}

impl fmt::Display for ServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServeError::Runtime(_) => f.write_str("cannot start async server runtime"),
            ServeError::Register { listener, .. } => {
                write!(f, "cannot register listener {listener} with async runtime")
            }
            ServeError::Broken { listener, .. } => {
                write!(f, "listener {listener} stopped accepting connections")
            }
            ServeError::DescriptorsExhausted { listener, .. } => write!(
                f,
                "cannot accept on {listener}: out of file descriptors with no open connections to close"
            ),
        }
    }
}

impl Error for ServeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ServeError::Runtime(error)
            | ServeError::Register { error, .. }
            | ServeError::Broken { error, .. }
            | ServeError::DescriptorsExhausted { error, .. } => Some(error),
        }
    }
}

impl ServeError {
    #[must_use]
    pub fn next_step(&self) -> &'static str {
        match self {
            ServeError::Runtime(_) => "check thread limits for this user or service and retry",
            ServeError::Register { .. } => {
                "check open-file limits for this user or service and retry"
            }
            ServeError::Broken { .. } => {
                "check that the listening socket and transport are still available, then restart"
            }
            ServeError::DescriptorsExhausted { .. } => {
                "raise the open-file limit (ulimit -n) or close other open descriptors, then restart"
            }
        }
    }
}
