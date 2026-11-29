// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_log::CountedClass;
use ftlproxy_plan::BootRecord;
use serde::{Deserialize, Serialize};

use super::{Outcome, Skipped};
use crate::qmp::RunState;
use crate::relay::Denial;

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "finding")]
pub(crate) enum Finding {
    PlanNotStarted(BootRecord),
    StepUnrecorded {
        step: String,
    },
    StepFailed {
        step: String,
    },
    StepRecordedRepeatedly {
        step: String,
        records: usize,
    },
    StepSkipped(Skipped),
    Emulated,
    UnexpectedRecord {
        step: String,
    },
    FatalLine {
        line: String,
    },
    TimedOut,
    Interrupted,
    VmHalted {
        state: RunState,
    },
    QemuExited {
        status: i32,
    },
    QemuSignaled,
    RelayExited {
        status: i32,
    },
    RelaySignaled,
    RelayKilled,
    RelayLogUnread,
    DeniedInRelayLog(Denial),
    DeniedInHostLog(Denial),
    SessionMissingFromHostLog {
        session: u32,
    },
    EventsMissingFromRelayLog {
        count: usize,
    },
    VmNotActedOn,
    EngineIdle {
        step: Option<String>,
        engine: CountedClass,
    },
    EngineWorkUnknown {
        step: Option<String>,
        engine: CountedClass,
    },
}

impl Finding {
    pub(crate) fn outcome(&self) -> Outcome {
        match self {
            Finding::StepSkipped(_)
            | Finding::Emulated
            | Finding::Interrupted
            | Finding::RelayLogUnread
            | Finding::EngineWorkUnknown { .. } => Outcome::Incomplete,
            Finding::PlanNotStarted(_)
            | Finding::StepUnrecorded { .. }
            | Finding::StepFailed { .. }
            | Finding::StepRecordedRepeatedly { .. }
            | Finding::UnexpectedRecord { .. }
            | Finding::FatalLine { .. }
            | Finding::TimedOut
            | Finding::VmHalted { .. }
            | Finding::QemuExited { .. }
            | Finding::QemuSignaled
            | Finding::RelayExited { .. }
            | Finding::RelaySignaled
            | Finding::RelayKilled
            | Finding::DeniedInRelayLog(_)
            | Finding::DeniedInHostLog(_)
            | Finding::SessionMissingFromHostLog { .. }
            | Finding::EventsMissingFromRelayLog { .. }
            | Finding::VmNotActedOn
            | Finding::EngineIdle { .. } => Outcome::Failed,
        }
    }
}
