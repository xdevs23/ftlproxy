// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;

use ftlproxy_report::NextStep;

/// Why the program calls no escape.
#[derive(Debug)]
pub(crate) enum Failure {
    Open(io::Error),
    /// Parameters of this many bytes, more than a command encodes.
    Oversized(usize),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Open(_) => f.write_str("cannot open the device file"),
            Failure::Oversized(size) => {
                write!(
                    f,
                    "parameters of {size} bytes are more than a command encodes"
                )
            }
        }
    }
}

impl Error for Failure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Failure::Open(error) => Some(error),
            Failure::Oversized(_) => None,
        }
    }
}

impl NextStep for Failure {
    fn next_step(&self) -> &'static str {
        match self {
            Failure::Open(_) => {
                "check that the guest presents the GPU, whose vendor gives it the device file"
            }
            Failure::Oversized(_) => "ask for fewer parameters",
        }
    }
}
