// SPDX-License-Identifier: GPL-3.0-only

use std::io;

use ftlproxy_causes::causes;
use ftlproxy_executor::errno;
use ftlproxy_log::RegionMapFailure;
use ftlproxy_wire::Errno;

use crate::kernel_vhost::MaxMemRegionsError;

#[derive(Debug)]
pub(crate) enum MapError {
    NoFrontend,
    Source(io::Error),
    LargerThanRegion {
        len: u64,
        size: u64,
    },
    NoRoom(NoRoom),
    KernelLimit(MaxMemRegionsError),
    StillMapped,
    Refused {
        offset: u64,
        len: u64,
        error: io::Error,
    },
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoRoom {
    NoSlot { used: usize, slots: usize },
    NoFreeRange { len: u64 },
}

pub(crate) struct Cancelled;

impl MapError {
    pub(crate) fn errno(&self) -> Errno {
        match self {
            MapError::NoFrontend => Errno::ENODEV,
            MapError::Source(error) => errno(error),
            MapError::LargerThanRegion { .. } | MapError::NoRoom(_) => Errno::ENOMEM,
            MapError::KernelLimit(_) | MapError::StillMapped | MapError::Refused { .. } => {
                Errno::EIO
            }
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
            &MapError::NoRoom(NoRoom::NoSlot { used, slots }) => {
                RegionMapFailure::NoSlot { used, slots }
            }
            &MapError::NoRoom(NoRoom::NoFreeRange { len }) => RegionMapFailure::NoFreeRange { len },
            MapError::KernelLimit(error) => RegionMapFailure::KernelLimitUnknown {
                error: causes(error),
            },
            MapError::StillMapped => RegionMapFailure::StillMapped,
            MapError::Refused { offset, len, error } => RegionMapFailure::Refused {
                offset: *offset,
                len: *len,
                error: causes(error),
            },
            MapError::Cancelled => RegionMapFailure::Cancelled,
        }
    }
}

impl From<NoRoom> for MapError {
    fn from(no_room: NoRoom) -> MapError {
        MapError::NoRoom(no_room)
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
