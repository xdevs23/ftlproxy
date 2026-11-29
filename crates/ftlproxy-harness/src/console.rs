// SPDX-License-Identifier: GPL-3.0-only

mod finding;
mod observation;
mod outcome;
mod verdict;

use std::time::Duration;

use ftlproxy_plan::{BootRecord, KernelLogRecord as _, Record};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

pub(crate) use self::finding::Finding;
pub(crate) use self::observation::{Ending, GuestObservation, Observed, Skipped};
pub(crate) use self::outcome::Outcome;
pub(crate) use self::verdict::{StepVerdict, Verdict};
use crate::engines::Window;

const HUNG_TASK_MESSAGE: &str = "blocked for more than";

const KERNEL_BUG_MARKERS: &[&str] = &[
    "BUG:",
    "WARNING:",
    "Oops",
    "Kernel panic",
    "general protection fault",
    "UBSAN:",
    "KASAN:",
    "possible circular locking dependency",
    HUNG_TASK_MESSAGE,
];

const INIT_STARTED_KERNEL_LINE: &str = "Run /init as init process";

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct Console {
    pub records: Vec<Received>,
    pub boot: Option<BootRecord>,
    pub fatal: Vec<String>,
    pub init: Option<Duration>,
    pub first_record: Option<Duration>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Received {
    #[serde(flatten)]
    pub record: Record,
    #[serde(with = "time::serde::rfc3339")]
    pub received: OffsetDateTime,
}

impl Console {
    pub(crate) fn read(
        &mut self,
        line: &str,
        at: Duration,
        received: OffsetDateTime,
    ) -> Option<&Record> {
        if line.contains(INIT_STARTED_KERNEL_LINE) {
            self.init = self.init.or(Some(at));
        }
        if KERNEL_BUG_MARKERS
            .iter()
            .any(|pattern| line.contains(pattern))
        {
            self.fatal.push(line.to_owned());
        }
        if let Some(boot) = BootRecord::from_console(line) {
            self.boot = Some(boot);
        }
        let record = Record::from_console(line)?;
        self.first_record = self.first_record.or(Some(at));
        self.records.push(Received { record, received });
        self.records.last().map(|received| &received.record)
    }

    fn windows(&self) -> impl Iterator<Item = (&Received, Window)> {
        let after =
            std::iter::once(None).chain(self.records.iter().map(|record| Some(record.received)));
        (self.records.iter().zip(after)).map(|(record, after)| {
            let window = Window {
                after,
                until: record.received,
            };
            (record, window)
        })
    }
}
