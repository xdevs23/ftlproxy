// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;

use ftlproxy_wire::Errno;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSizeError {
    NoQuery(Errno),
    NotRun,
    Failed(Errno),
    Malformed,
}

impl fmt::Display for RegionSizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegionSizeError::NoQuery(errno) => {
                write!(f, "the driver fails the query of the memory: {errno:?}")
            }
            RegionSizeError::NotRun => f.write_str("the session could not run the query"),
            RegionSizeError::Failed(errno) => {
                write!(f, "the query of the memory failed: {errno:?}")
            }
            RegionSizeError::Malformed => f.write_str("the reply of the query does not parse"),
        }
    }
}

impl Error for RegionSizeError {}
