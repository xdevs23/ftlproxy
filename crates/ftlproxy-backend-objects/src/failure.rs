// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_executor::{CallError, Denied};
use ftlproxy_log::{Cause, CompletionStep, RecordedId, RegionMapFailure};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ObjectId;

#[derive(Debug)]
pub enum Failure {
    Call(CallError),
    Denied {
        nr: u32,
        selector: Option<u32>,
        denied: Denied,
    },
    Refused {
        nr: u32,
        selector: Option<u32>,
        errno: Errno,
    },
    MapRefused {
        object: ObjectId,
        refusal: MapRefusal,
    },
    Completion {
        step: CompletionStep,
        error: Option<CallError>,
    },
    RecordsDiverged {
        nr: u32,
        created: RecordedId,
    },
    ImportDiverged {
        object: ObjectId,
    },
}

impl Failure {
    #[must_use]
    pub fn errno(&self) -> Errno {
        match self {
            Failure::Call(error) => error.errno(),
            Failure::Denied { denied, .. } => denied.errno(),
            Failure::Refused { errno, .. } => *errno,
            Failure::MapRefused { refusal, .. } => refusal.errno(),
            Failure::Completion { .. }
            | Failure::RecordsDiverged { .. }
            | Failure::ImportDiverged { .. } => CallError::Lost.errno(),
        }
    }
}

impl From<CallError> for Failure {
    fn from(error: CallError) -> Failure {
        Failure::Call(error)
    }
}

impl From<Errno> for Failure {
    fn from(errno: Errno) -> Failure {
        Failure::Call(CallError::Refused(errno))
    }
}

impl From<Failure> for Cause {
    fn from(failure: Failure) -> Cause {
        match failure {
            Failure::Call(error) => error.into(),
            Failure::Denied { denied, .. } => Cause::from(&denied),
            Failure::Refused { errno, .. } => Cause::Refused { errno: errno.get() },
            Failure::MapRefused { refusal, .. } => Cause::Refused {
                errno: refusal.errno().get(),
            },
            Failure::Completion { step, error } => Cause::Completion {
                step,
                error: error.map(|error| Box::new(error.into())),
            },
            Failure::RecordsDiverged { nr, created } => Cause::RecordsDiverged { nr, created },
            Failure::ImportDiverged { object } => Cause::ImportDiverged {
                object: object.get(),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapRefusal {
    NoRegion,
    UnknownObject,
    NotMappable,
}

impl MapRefusal {
    #[must_use]
    pub fn errno(self) -> Errno {
        match self {
            MapRefusal::NoRegion => Errno::ENODEV,
            MapRefusal::UnknownObject | MapRefusal::NotMappable => Errno::EINVAL,
        }
    }
}

impl From<MapRefusal> for RegionMapFailure {
    fn from(refusal: MapRefusal) -> RegionMapFailure {
        match refusal {
            MapRefusal::NoRegion => RegionMapFailure::NoRegion,
            MapRefusal::UnknownObject => RegionMapFailure::UnknownObject,
            MapRefusal::NotMappable => RegionMapFailure::NotMappable,
        }
    }
}
