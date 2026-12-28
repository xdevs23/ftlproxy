// SPDX-License-Identifier: GPL-3.0-only

use std::io;

use ftlproxy_causes::causes;
use ftlproxy_executor::errno;
use ftlproxy_log::RegionMapFailure;
use ftlproxy_wire::Errno;

#[derive(Debug)]
pub(crate) enum MapError {
    NoFrontend,
    Source(io::Error),
    LargerThanRegion {
        len: u64,
        size: u64,
    },
    NoFreeRange {
        len: u64,
    },
    StillMapped,
    KeptWithOtherLength {
        len: u64,
        kept: u64,
    },
    Refused {
        offset: u64,
        len: u64,
        error: io::Error,
    },
    Cancelled,
}

pub(crate) struct Cancelled;

impl MapError {
    pub(crate) fn errno(&self) -> Errno {
        match self {
            MapError::NoFrontend => Errno::ENODEV,
            MapError::Source(error) => errno(error),
            MapError::LargerThanRegion { .. } | MapError::NoFreeRange { .. } => Errno::ENOMEM,
            MapError::StillMapped | MapError::Refused { .. } => Errno::EIO,
            MapError::KeptWithOtherLength { .. } => Errno::EBUSY,
            MapError::Cancelled => Errno::ECANCELED,
        }
    }
}

impl From<&MapError> for RegionMapFailure {
    fn from(error: &MapError) -> RegionMapFailure {
        match error {
            MapError::NoFrontend => RegionMapFailure::NoFrontend,
            MapError::Source(error) => RegionMapFailure::SourceUnreadable {
                error: causes(error),
            },
            &MapError::LargerThanRegion { len, size } => {
                RegionMapFailure::LargerThanRegion { len, size }
            }
            &MapError::NoFreeRange { len } => RegionMapFailure::NoFreeRange { len },
            MapError::StillMapped => RegionMapFailure::StillMapped,
            &MapError::KeptWithOtherLength { len, kept } => {
                RegionMapFailure::KeptWithOtherLength { len, kept }
            }
            MapError::Refused { offset, len, error } => RegionMapFailure::Refused {
                offset: *offset,
                len: *len,
                error: causes(error),
            },
            MapError::Cancelled => RegionMapFailure::Cancelled,
        }
    }
}

impl From<Cancelled> for MapError {
    fn from(Cancelled: Cancelled) -> MapError {
        MapError::Cancelled
    }
}

impl From<Cancelled> for Errno {
    fn from(Cancelled: Cancelled) -> Errno {
        Errno::ECANCELED
    }
}
