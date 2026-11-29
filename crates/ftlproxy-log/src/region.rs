// SPDX-License-Identifier: GPL-3.0-only

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum RegionStep {
    Map(RegionMapOutcome),
    Release,
    ReleaseAck(ReleaseAckOutcome),
    Unmap {
        offset: u64,
        len: u64,
        #[serde(flatten)]
        outcome: RegionUnmapOutcome,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RegionMapOutcome {
    Kept {
        offset: u64,
    },
    Added {
        offset: u64,
        len: u64,
    },
    Failed {
        errno: u32,
        #[serde(flatten)]
        cause: RegionMapFailure,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cause", rename_all = "snake_case")]
pub enum RegionMapFailure {
    NoRegion,
    UnknownObject,
    NotMappable,
    NoFrontend,
    SourceUnreadable {
        error: String,
    },
    LargerThanRegion {
        len: u64,
        size: u64,
    },
    NoSlot {
        used: usize,
        slots: usize,
    },
    NoFreeRange {
        len: u64,
    },
    KernelLimitUnknown {
        error: String,
    },
    StillMapped,
    Refused {
        offset: u64,
        len: u64,
        error: String,
    },
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ReleaseAckOutcome {
    Abandoned,
    NotAsked,
    NoMapping,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RegionUnmapOutcome {
    Removed,
    Refused {
        error: String,
        range: RangeAfterRefusal,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RangeAfterRefusal {
    StillAllocated,
    DroppedByFrontend,
}
