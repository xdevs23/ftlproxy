// SPDX-License-Identifier: GPL-3.0-only

use std::time::Duration;

use ftlproxy_core::EngineClass;
use ftlproxy_log::{
    BusyCounter, BusyUnit, BusyValue, CountedClass, CountedEngine, EngineCounters, Event,
    Record as LogRecord,
};
use ftlproxy_plan::{KernelLogRecord as _, Plan, Record};
use time::OffsetDateTime;

use crate::console::{Console, Ending, GuestObservation, Observed, Verdict};
use crate::relay::Denial;

pub(super) const PLAN: &str = r#"
    [[step]]
    name = "a"
    action.syncobj = "/dev/null"

    [[step]]
    name = "b"
    action.syncobj = "/dev/null"
"#;

pub(super) fn at(seconds: i64) -> OffsetDateTime {
    OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(seconds)
}

pub(super) fn console(lines: &[&str]) -> Console {
    let mut console = Console::default();
    for (second, line) in (0..).zip(lines) {
        let _kept_in_the_console =
            console.read(line, Duration::from_secs(second), at(second.cast_signed()));
    }
    console
}

pub(super) fn relay_log(events: Vec<(i64, Event)>) -> Vec<LogRecord> {
    (events.into_iter())
        .map(|(seconds, event)| LogRecord {
            time: at(seconds),
            event,
        })
        .collect()
}

pub(super) fn counted_class(class: EngineClass) -> CountedClass {
    CountedClass::try_from(class).unwrap()
}

pub(super) fn counted(session: u32, engines: &[(CountedClass, u64)]) -> Event {
    let engines = engines.iter().map(|&(class, busy)| BusyCounter {
        engine: CountedEngine::Class(class),
        unit: BusyUnit::Cycles,
        value: BusyValue::Counted(busy),
    });
    Event::EngineBusy {
        session,
        counters: EngineCounters::Read {
            counters: engines.collect(),
        },
    }
}

pub(super) fn record(step: &str, ok: bool) -> String {
    let line = Record {
        step: step.into(),
        ok,
    }
    .kmsg_line();
    format!(
        "[    2.000000] {}",
        line.trim_start_matches("<5>").trim_end()
    )
}

pub(super) fn ending() -> Ending {
    Ending {
        interrupted: false,
        halted: None,
        exit_status: Some(0),
        total: Duration::from_secs(9),
    }
}

pub(super) fn observation(lines: &[&str]) -> GuestObservation {
    GuestObservation {
        skipped: Vec::new(),
        console: console(lines),
        ending: ending(),
        relay: None,
        vm_actions: None,
    }
}

pub(super) fn observed<'a>(plan: &'a Plan, lines: &[&str]) -> Observed<'a> {
    Observed {
        plan,
        executor: None,
        observation: observation(lines),
        denied: Vec::new(),
        host_log: None,
        missing_events: Vec::new(),
        engine_activity: None,
        artifacts: Vec::new(),
    }
}

pub(super) fn denial() -> Denial {
    Denial {
        session: 3,
        nr: 0x45,
        selector: None,
        why: "the call breaks a rule".into(),
    }
}

pub(super) fn verdict(lines: &[&str]) -> Verdict {
    Verdict::new(observed(&Plan::parse(PLAN).unwrap(), lines))
}
