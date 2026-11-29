// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_log::{BusyUnit, CountedClass, CountedEngine, FdinfoStep};
use maud::{Markup, html};

use super::{FAILED, INCOMPLETE, PASSED, State};
use crate::console::StepVerdict;
use crate::engines::{
    EngineActivity, EngineCheck, EngineTotal, EngineWork, Uncounted, Unplaced, WhyUncounted,
    WhyUnplaced, totals, uncounted,
};

pub(super) fn engine_work(
    activity: Option<&EngineActivity>,
    steps: &[StepVerdict],
    checks: &[EngineCheck],
) -> Markup {
    html! {
        div.engines {
            @match activity {
                None => p.empty { "The run has no sessions that record the work of the engines" },
                Some(activity) => (busy_table(activity, steps)),
            }
            @if !checks.is_empty() {
                ul.checks {
                    @for check in checks {
                        @let state = work_state(check.work);
                        li {
                            (step_or_plan_label(check.step.as_deref())) " requires "
                            (class_label(check.engine)) " busy: "
                            span.state.(state.class) { (state.label) }
                        }
                    }
                }
            }
        }
    }
}

fn busy_table(activity: &EngineActivity, steps: &[StepVerdict]) -> Markup {
    let run = totals(&activity.sessions);
    let unknown: Vec<String> = (uncounted(&activity.sessions).iter())
        .map(uncounted_label)
        .collect();
    let steps: Vec<(&str, &[Unplaced], Vec<EngineTotal>)> = (steps.iter())
        .filter_map(|step| {
            let sessions = step.sessions.as_ref()?;
            let totals = totals(activity.sessions_in(&sessions.inside));
            Some((step.step.as_str(), sessions.unplaced.as_slice(), totals))
        })
        .collect();
    let busy_of = |totals: &[EngineTotal], counter: &EngineTotal| {
        let total = (totals.iter())
            .find(|total| total.engine == counter.engine && total.unit == counter.unit);
        total.map_or_else(|| "–".to_owned(), |total| total.busy.to_string())
    };
    html! {
        @if run.is_empty() {
            p.empty { "No session recorded the busy time of any engine" }
        } @else {
            div.busy-scroll {
                table.busy {
                    thead {
                        tr {
                            th { "Busy" }
                            @for total in &run {
                                th.count {
                                    (engine_label(&total.engine)) " (" (unit_label(total.unit)) ")"
                                }
                            }
                        }
                    }
                    tbody {
                        tr.whole-run {
                            td { "Whole run" }
                            @for total in &run { td.count { (total.busy) } }
                        }
                        @for (step, _, totals) in &steps {
                            tr {
                                td { "Step " (step) }
                                @for total in &run {
                                    td.count { (busy_of(totals, total)) }
                                }
                            }
                        }
                    }
                }
            }
        }
        @if !unknown.is_empty() {
            p.uncounted { "Unknown counters: " (unknown.join(", ")) }
        }
        @for (step, unplaced, _) in &steps {
            @if !unplaced.is_empty() {
                @let unplaced: Vec<String> = unplaced.iter().map(unplaced_label).collect();
                p.uncounted { "Step " (step) " may also have used: " (unplaced.join(", ")) }
            }
        }
    }
}

pub(super) fn step_or_plan_label(step: Option<&str>) -> String {
    step.map_or_else(|| "Plan".to_owned(), |step| format!("Step {step}"))
}

fn uncounted_label(uncounted: &Uncounted) -> String {
    let why = match &uncounted.why {
        WhyUncounted::NotRecorded => "not recorded".to_owned(),
        WhyUncounted::HostLogUnread => "the run does not read the host log".to_owned(),
        WhyUncounted::RecordedTwice => "recorded twice".to_owned(),
        WhyUncounted::Unread { step, errno } => {
            let step = match step {
                FdinfoStep::Open => "opened",
                FdinfoStep::Read => "read",
            };
            match errno {
                Some(errno) => format!("its fdinfo could not be {step}, error number {errno}"),
                None => format!("its fdinfo could not be {step}"),
            }
        }
        WhyUncounted::NotCounted => "not counted by the driver".to_owned(),
        WhyUncounted::NotANumber { engine, unit } => format!(
            "a value in {} that is not a number for {}",
            unit_label(*unit),
            engine_label(engine)
        ),
        WhyUncounted::ListedTwice { engine, unit } => format!(
            "{} listed twice in {}",
            engine_label(engine),
            unit_label(*unit)
        ),
    };
    format!("session {} ({why})", uncounted.session)
}

fn unplaced_label(unplaced: &Unplaced) -> String {
    let why = match unplaced.why {
        WhyUnplaced::CrossesWindow => "open within and outside the window of the step",
        WhyUnplaced::HostClock => "timed by the clock of the host service",
        WhyUnplaced::Untimed => "its opening or closing is not in the relay log",
    };
    format!("session {} ({why})", unplaced.session)
}

fn work_state(work: EngineWork) -> State {
    match work {
        EngineWork::Busy => State {
            label: "Busy",
            ..PASSED
        },
        EngineWork::Idle => State {
            label: "Idle",
            ..FAILED
        },
        EngineWork::Unknown => State {
            label: "Unknown",
            ..INCOMPLETE
        },
    }
}

fn engine_label(engine: &CountedEngine) -> String {
    match engine {
        CountedEngine::Class(class) => class_label(*class).to_owned(),
        CountedEngine::Unknown(name) => format!("Unknown engine {name}"),
    }
}

fn unit_label(unit: BusyUnit) -> &'static str {
    match unit {
        BusyUnit::Cycles => "cycles",
        BusyUnit::Nanoseconds => "ns",
    }
}

pub(super) fn class_label(class: CountedClass) -> &'static str {
    match class {
        CountedClass::Render => "Render",
        CountedClass::Copy => "Copy",
        CountedClass::VideoDecode => "Video decode",
        CountedClass::VideoEnhance => "Video enhance",
        CountedClass::Compute => "Compute",
    }
}

#[cfg(test)]
mod tests {
    use ftlproxy_log::{BusyCounter, BusyValue, EngineCounters, Event, Record};
    use time::OffsetDateTime;

    use super::*;
    use crate::engines::{HostService, Window};

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(seconds)
    }

    fn record(seconds: i64, event: Event) -> Record {
        Record {
            time: at(seconds),
            event,
        }
    }

    fn counted(session: u32, engines: &[(CountedEngine, BusyUnit, u64)]) -> Event {
        let engines = engines.iter().map(|(engine, unit, busy)| BusyCounter {
            engine: engine.clone(),
            unit: *unit,
            value: BusyValue::Counted(*busy),
        });
        Event::EngineBusy {
            session,
            counters: EngineCounters::Read {
                counters: engines.collect(),
            },
        }
    }

    #[test]
    fn the_page_shows_the_busy_time_of_the_run_and_of_each_step_with_what_it_cannot_place() {
        let video = CountedEngine::Class(CountedClass::VideoDecode);
        let other = CountedEngine::Unknown("other".into());
        let render = CountedEngine::Class(CountedClass::Render);
        let opened = |seconds, session| record(seconds, Event::SessionOpened { session });
        let activity = EngineActivity::of(
            &[
                opened(1, 3),
                opened(1, 5),
                record(
                    2,
                    counted(
                        3,
                        &[
                            (video, BusyUnit::Cycles, 4100),
                            (other, BusyUnit::Cycles, 0),
                        ],
                    ),
                ),
                opened(3, 4),
                record(5, counted(5, &[(render, BusyUnit::Nanoseconds, 7)])),
            ],
            HostService::Absent,
        );
        let step = |name: &str, after: Option<i64>, until| StepVerdict {
            step: name.into(),
            records: 1,
            ok: true,
            sessions: Some(activity.attribute(Window {
                after: after.map(at),
                until: at(until),
            })),
        };
        let steps = [step("decode", None, 2), step("scale", Some(2), 4)];
        let check = EngineCheck {
            step: Some("decode".into()),
            engine: CountedClass::VideoDecode,
            work: EngineWork::Busy,
        };
        let page = engine_work(Some(&activity), &steps, &[check]).into_string();
        let count = |busy: &str| format!("<td class=\"count\">{busy}</td>");
        for shown in [
            "<th class=\"count\">Video decode (cycles)</th><th class=\"count\">Unknown engine other \
             (cycles)</th><th class=\"count\">Render (ns)</th>"
                .to_owned(),
            format!(
                "<tr class=\"whole-run\"><td>Whole run</td>{}{}{}</tr>",
                count("4100"),
                count("0"),
                count("7")
            ),
            format!(
                "<tr><td>Step decode</td>{}{}{}</tr>",
                count("4100"),
                count("0"),
                count("–")
            ),
            format!(
                "<tr><td>Step scale</td>{}{}{}</tr>",
                count("–"),
                count("–"),
                count("–")
            ),
            "Unknown counters: session 4 (not recorded)".to_owned(),
            "Step decode may also have used: session 5 (open within and outside the window of the \
             step)"
                .to_owned(),
            "Step scale may also have used: session 5 (open within and outside the window of the \
             step), session 4 (its opening or closing is not in the relay log)"
                .to_owned(),
            "Step decode requires Video decode busy: <span class=\"state passed\">Busy</span>"
                .to_owned(),
        ] {
            assert!(page.contains(&shown), "{shown} in {page}");
        }
        let without_relay = engine_work(None, &[], &[]).into_string();
        assert!(without_relay.contains("no sessions"), "{without_relay}");
        let idle = EngineActivity::of(&[opened(1, 3)], HostService::Absent);
        let idle = engine_work(Some(&idle), &[], &[]).into_string();
        assert!(idle.contains("No session recorded the busy time"), "{idle}");
    }
}
