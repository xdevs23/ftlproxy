// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_log::{
    BusyCounter, BusyUnit, BusyValue, CountedClass, CountedEngine, EngineCounters, Event,
    FdinfoStep, Record,
};
use ftlproxy_plan::Plan;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct EngineActivity {
    pub sessions: Vec<SessionBusy>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct SessionBusy {
    pub session: u32,
    #[serde(with = "time::serde::rfc3339::option")]
    pub opened: Option<OffsetDateTime>,
    pub recorded: Recorded,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub(crate) enum Recorded {
    Relay {
        #[serde(with = "time::serde::rfc3339")]
        closed: OffsetDateTime,
        counters: EngineCounters,
    },
    HostService {
        counters: EngineCounters,
    },
    Twice,
    HostLogUnread,
    Nowhere,
}

#[derive(Clone, Copy)]
pub(crate) enum HostService<'a> {
    Absent,
    Read(&'a [Record]),
    LogUnread,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EngineTotal {
    pub engine: CountedEngine,
    pub unit: BusyUnit,
    pub busy: u128,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Uncounted {
    pub session: u32,
    pub why: WhyUncounted,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WhyUncounted {
    NotRecorded,
    HostLogUnread,
    RecordedTwice,
    Unread {
        step: FdinfoStep,
        errno: Option<u32>,
    },
    NotCounted,
    NotANumber {
        engine: CountedEngine,
        unit: BusyUnit,
    },
    ListedTwice {
        engine: CountedEngine,
        unit: BusyUnit,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Window {
    #[serde(with = "time::serde::rfc3339::option")]
    pub after: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub until: OffsetDateTime,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct StepSessions {
    pub window: Window,
    pub inside: Vec<u32>,
    pub unplaced: Vec<Unplaced>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Unplaced {
    pub session: u32,
    #[serde(flatten)]
    pub why: WhyUnplaced,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub(crate) enum WhyUnplaced {
    CrossesWindow,
    HostClock,
    Untimed,
}

enum Placement {
    Inside,
    Outside,
    Unplaced(WhyUnplaced),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EngineWork {
    Busy,
    Idle,
    Unknown,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct EngineCheck {
    pub step: Option<String>,
    pub engine: CountedClass,
    pub work: EngineWork,
}

impl EngineActivity {
    pub(crate) fn of(relay_log: &[Record], host_service: HostService<'_>) -> EngineActivity {
        let mut activity = EngineActivity::default();
        for record in relay_log {
            match &record.event {
                Event::SessionOpened { session } => {
                    let opened = &mut activity.session(*session).opened;
                    *opened = opened.or(Some(record.time));
                }
                Event::EngineBusy { session, counters } => {
                    activity.session(*session).record(Recorded::Relay {
                        closed: record.time,
                        counters: counters.clone(),
                    });
                }
                _ => {}
            }
        }
        match host_service {
            HostService::Absent => {}
            HostService::Read(host_log) => activity.record_host_log(host_log),
            HostService::LogUnread => activity.record_host_log_unread(),
        }
        activity
    }

    fn record_host_log(&mut self, host_log: &[Record]) {
        for record in host_log {
            if let Event::EngineBusy { session, counters } = &record.event {
                let counters = counters.clone();
                (self.session(*session)).record(Recorded::HostService { counters });
            }
        }
    }

    fn record_host_log_unread(&mut self) {
        let unrecorded =
            (self.sessions.iter_mut()).filter(|busy| busy.recorded == Recorded::Nowhere);
        for busy in unrecorded {
            busy.recorded = Recorded::HostLogUnread;
        }
    }

    fn session(&mut self, session: u32) -> &mut SessionBusy {
        let index = self
            .sessions
            .iter()
            .position(|busy| busy.session == session);
        let index = index.unwrap_or_else(|| {
            self.sessions.push(SessionBusy {
                session,
                opened: None,
                recorded: Recorded::Nowhere,
            });
            self.sessions.len() - 1
        });
        &mut self.sessions[index]
    }

    pub(crate) fn attribute(&self, window: Window) -> StepSessions {
        let mut step = StepSessions {
            window,
            inside: Vec::new(),
            unplaced: Vec::new(),
        };
        for busy in &self.sessions {
            let session = busy.session;
            match busy.place(&window) {
                Placement::Inside => step.inside.push(session),
                Placement::Outside => {}
                Placement::Unplaced(why) => step.unplaced.push(Unplaced { session, why }),
            }
        }
        step
    }

    pub(crate) fn sessions_in<'a>(
        &'a self,
        ids: &'a [u32],
    ) -> impl Iterator<Item = &'a SessionBusy> + Clone {
        (self.sessions.iter()).filter(|busy| ids.contains(&busy.session))
    }

    pub(crate) fn run_work(&self, class: CountedClass) -> EngineWork {
        work(class, &self.sessions, false)
    }

    pub(crate) fn step_work(&self, class: CountedClass, step: &StepSessions) -> EngineWork {
        let sessions = self.sessions_in(&step.inside);
        work(class, sessions, !step.unplaced.is_empty())
    }
}

impl SessionBusy {
    fn record(&mut self, recorded: Recorded) {
        self.recorded = match self.recorded {
            Recorded::Nowhere => recorded,
            _ => Recorded::Twice,
        };
    }

    fn engines(&self) -> Result<&[BusyCounter], WhyUncounted> {
        let counters = match &self.recorded {
            Recorded::Relay { counters, .. } | Recorded::HostService { counters } => counters,
            Recorded::Twice => return Err(WhyUncounted::RecordedTwice),
            Recorded::HostLogUnread => return Err(WhyUncounted::HostLogUnread),
            Recorded::Nowhere => return Err(WhyUncounted::NotRecorded),
        };
        match counters {
            EngineCounters::Read { counters } if counters.is_empty() => {
                Err(WhyUncounted::NotCounted)
            }
            EngineCounters::Read { counters } => Ok(counters),
            EngineCounters::Unread { step, errno } => Err(WhyUncounted::Unread {
                step: *step,
                errno: *errno,
            }),
        }
    }

    fn place(&self, window: &Window) -> Placement {
        let closed = match self.recorded {
            Recorded::Relay { closed, .. } => Some(closed),
            Recorded::HostService { .. }
            | Recorded::Twice
            | Recorded::HostLogUnread
            | Recorded::Nowhere => None,
        };
        let after_start = |time: OffsetDateTime| window.after.is_none_or(|after| time > after);
        let before_end = |time: OffsetDateTime| time <= window.until;
        match (self.opened, closed) {
            (Some(opened), _) if !before_end(opened) => Placement::Outside,
            (_, Some(closed)) if !after_start(closed) => Placement::Outside,
            (Some(opened), Some(closed)) if after_start(opened) && before_end(closed) => {
                Placement::Inside
            }
            (Some(_), Some(_)) => Placement::Unplaced(WhyUnplaced::CrossesWindow),
            _ => Placement::Unplaced(match self.recorded {
                Recorded::HostService { .. } => WhyUnplaced::HostClock,
                Recorded::Relay { .. }
                | Recorded::Twice
                | Recorded::HostLogUnread
                | Recorded::Nowhere => WhyUnplaced::Untimed,
            }),
        }
    }
}

impl WhyUncounted {
    fn hides(&self, engine: &CountedEngine) -> bool {
        match self {
            WhyUncounted::NotANumber {
                engine: unknown, ..
            }
            | WhyUncounted::ListedTwice {
                engine: unknown, ..
            } => unknown == engine,
            WhyUncounted::NotRecorded
            | WhyUncounted::HostLogUnread
            | WhyUncounted::RecordedTwice
            | WhyUncounted::Unread { .. }
            | WhyUncounted::NotCounted => true,
        }
    }
}

pub(crate) fn totals<'a>(sessions: impl IntoIterator<Item = &'a SessionBusy>) -> Vec<EngineTotal> {
    let mut totals: Vec<EngineTotal> = Vec::new();
    let counted = sessions.into_iter().filter_map(|busy| busy.engines().ok());
    for BusyCounter {
        engine,
        unit,
        value,
    } in counted.flatten()
    {
        let BusyValue::Counted(busy) = *value else {
            continue;
        };
        let total =
            (totals.iter_mut()).find(|total| total.engine == *engine && total.unit == *unit);
        match total {
            Some(total) => total.busy += u128::from(busy),
            None => totals.push(EngineTotal {
                engine: engine.clone(),
                unit: *unit,
                busy: u128::from(busy),
            }),
        }
    }
    totals
}

pub(crate) fn uncounted<'a>(sessions: impl IntoIterator<Item = &'a SessionBusy>) -> Vec<Uncounted> {
    let mut uncounted = Vec::new();
    for busy in sessions {
        let session = busy.session;
        let engines = match busy.engines() {
            Ok(engines) => engines,
            Err(why) => {
                uncounted.push(Uncounted { session, why });
                continue;
            }
        };
        for BusyCounter {
            engine,
            unit,
            value,
        } in engines
        {
            let (engine, unit) = (engine.clone(), *unit);
            let why = match value {
                BusyValue::Counted(_) => continue,
                BusyValue::NotANumber => WhyUncounted::NotANumber { engine, unit },
                BusyValue::ListedTwice => WhyUncounted::ListedTwice { engine, unit },
            };
            uncounted.push(Uncounted { session, why });
        }
    }
    uncounted
}

fn work<'a>(
    class: CountedClass,
    sessions: impl IntoIterator<Item = &'a SessionBusy> + Clone,
    unplaced: bool,
) -> EngineWork {
    let engine = CountedEngine::Class(class);
    let busy = totals(sessions.clone())
        .iter()
        .any(|total| total.engine == engine && total.busy > 0);
    let hidden = uncounted(sessions)
        .iter()
        .any(|uncounted| uncounted.why.hides(&engine));
    if busy {
        EngineWork::Busy
    } else if hidden || unplaced {
        EngineWork::Unknown
    } else {
        EngineWork::Idle
    }
}

pub(crate) fn engine_checks<'a>(
    plan: &Plan,
    activity: Option<&EngineActivity>,
    sessions_of: impl Fn(&str) -> Option<&'a StepSessions>,
) -> Vec<EngineCheck> {
    let of_plan = plan.busy_engines.iter().map(|&engine| EngineCheck {
        step: None,
        engine,
        work: activity.map_or(EngineWork::Unknown, |activity| activity.run_work(engine)),
    });
    let of_steps = plan.steps.iter().flat_map(|step| {
        let sessions = sessions_of(&step.name);
        step.busy_engines.iter().map(move |&engine| EngineCheck {
            step: Some(step.name.clone()),
            engine,
            work: match (activity, sessions) {
                (Some(activity), Some(sessions)) => activity.step_work(engine, sessions),
                _ => EngineWork::Unknown,
            },
        })
    });
    of_plan.chain(of_steps).collect()
}

#[cfg(test)]
mod tests {
    use ftlproxy_core::EngineClass;

    use super::*;

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(seconds)
    }

    fn record(seconds: i64, event: Event) -> Record {
        Record {
            time: at(seconds),
            event,
        }
    }

    fn opened(seconds: i64, session: u32) -> Record {
        record(seconds, Event::SessionOpened { session })
    }

    fn read_counters(seconds: i64, session: u32, engines: Vec<BusyCounter>) -> Record {
        let counters = EngineCounters::Read { counters: engines };
        record(seconds, Event::EngineBusy { session, counters })
    }

    fn read(seconds: i64, session: u32, engines: &[(CountedEngine, BusyValue)]) -> Record {
        let engines = engines.iter().cloned();
        let engines = engines.map(|(engine, value)| BusyCounter {
            engine,
            unit: BusyUnit::Cycles,
            value,
        });
        read_counters(seconds, session, engines.collect())
    }

    fn counted(class: EngineClass) -> CountedClass {
        CountedClass::try_from(class).unwrap()
    }

    fn class(class: EngineClass) -> CountedEngine {
        CountedEngine::Class(counted(class))
    }

    fn window(after: Option<i64>, until: i64) -> Window {
        Window {
            after: after.map(at),
            until: at(until),
        }
    }

    const VIDEO: EngineClass = EngineClass::VideoDecode;
    const ENHANCE: EngineClass = EngineClass::VideoEnhance;
    const RENDER: EngineClass = EngineClass::Render;

    #[test]
    fn the_busy_time_of_each_engine_adds_up_over_the_sessions_in_the_order_first_listed() {
        let other = CountedEngine::Unknown("other".into());
        let first = [
            (class(VIDEO), BusyValue::Counted(u64::MAX)),
            (class(RENDER), BusyValue::Counted(0)),
        ];
        let second = [
            (other.clone(), BusyValue::Counted(7)),
            (class(VIDEO), BusyValue::Counted(1)),
        ];
        let activity = EngineActivity::of(
            &[
                opened(1, 3),
                opened(2, 4),
                read(3, 3, &first),
                read(4, 4, &second),
            ],
            HostService::Absent,
        );
        let total = |engine, busy| EngineTotal {
            engine,
            unit: BusyUnit::Cycles,
            busy,
        };
        assert_eq!(
            totals(&activity.sessions),
            [
                total(class(VIDEO), u128::from(u64::MAX) + 1),
                total(class(RENDER), 0),
                total(other, 7),
            ]
        );
        assert_eq!(uncounted(&activity.sessions), []);
        assert_eq!(activity.run_work(counted(VIDEO)), EngineWork::Busy);
        assert_eq!(activity.run_work(counted(RENDER)), EngineWork::Idle);
        assert_eq!(
            activity.run_work(counted(ENHANCE)),
            EngineWork::Idle,
            "a class that the driver does not list for any file"
        );
        let json = serde_json::to_string(&activity).unwrap();
        let read: EngineActivity = serde_json::from_str(&json).unwrap();
        assert_eq!(read, activity, "{json}");
    }

    #[test]
    fn a_session_without_counters_leaves_only_busy_classes_known() {
        let unread_event = Event::EngineBusy {
            session: 5,
            counters: EngineCounters::Unread {
                step: FdinfoStep::Read,
                errno: Some(5),
            },
        };
        let busy = [
            (class(VIDEO), BusyValue::Counted(9)),
            (class(RENDER), BusyValue::Counted(0)),
        ];
        let unread = WhyUncounted::Unread {
            step: FdinfoStep::Read,
            errno: Some(5),
        };
        for (other, why) in [
            (vec![opened(4, 5)], WhyUncounted::NotRecorded),
            (vec![record(4, unread_event.clone())], unread),
            (vec![read(4, 5, &[])], WhyUncounted::NotCounted),
            (
                vec![read(4, 5, &busy), read(5, 5, &busy)],
                WhyUncounted::RecordedTwice,
            ),
        ] {
            let relay_log = [vec![opened(1, 3), read(2, 3, &busy)], other].concat();
            let activity = EngineActivity::of(&relay_log, HostService::Absent);
            assert_eq!(
                uncounted(&activity.sessions),
                [Uncounted { session: 5, why }]
            );
            assert_eq!(activity.run_work(counted(VIDEO)), EngineWork::Busy);
            assert_eq!(activity.run_work(counted(RENDER)), EngineWork::Unknown);
        }
    }

    #[test]
    fn a_session_without_counters_in_a_run_that_reads_no_host_log_blames_the_unread_log() {
        let busy = [(class(VIDEO), BusyValue::Counted(9))];
        let relay_log = [opened(1, 3), read(2, 3, &busy), opened(3, 4)];
        let activity = EngineActivity::of(&relay_log, HostService::LogUnread);
        let unread = Uncounted {
            session: 4,
            why: WhyUncounted::HostLogUnread,
        };
        assert_eq!(uncounted(&activity.sessions), [unread]);
        assert_eq!(activity.run_work(counted(VIDEO)), EngineWork::Busy);
        assert_eq!(activity.run_work(counted(RENDER)), EngineWork::Unknown);
    }

    #[test]
    fn an_engine_without_one_number_leaves_only_that_engine_unknown() {
        for (value, why) in [
            (
                BusyValue::NotANumber,
                WhyUncounted::NotANumber {
                    engine: class(VIDEO),
                    unit: BusyUnit::Cycles,
                },
            ),
            (
                BusyValue::ListedTwice,
                WhyUncounted::ListedTwice {
                    engine: class(VIDEO),
                    unit: BusyUnit::Cycles,
                },
            ),
        ] {
            let engines = [
                (class(VIDEO), value),
                (class(RENDER), BusyValue::Counted(0)),
            ];
            let activity = EngineActivity::of(&[read(1, 3, &engines)], HostService::Absent);
            assert_eq!(
                uncounted(&activity.sessions),
                [Uncounted { session: 3, why }]
            );
            assert_eq!(activity.run_work(counted(VIDEO)), EngineWork::Unknown);
            assert_eq!(activity.run_work(counted(RENDER)), EngineWork::Idle);
        }
    }

    #[test]
    fn the_busy_time_of_an_engine_adds_up_per_unit_and_either_unit_shows_it_busy() {
        let counter = |unit, busy| BusyCounter {
            engine: class(RENDER),
            unit,
            value: BusyValue::Counted(busy),
        };
        let first = vec![
            counter(BusyUnit::Cycles, 0),
            counter(BusyUnit::Nanoseconds, 50),
        ];
        let second = vec![counter(BusyUnit::Nanoseconds, 25)];
        let activity = EngineActivity::of(
            &[read_counters(1, 3, first), read_counters(2, 4, second)],
            HostService::Absent,
        );
        let total = |unit, busy| EngineTotal {
            engine: class(RENDER),
            unit,
            busy,
        };
        assert_eq!(
            totals(&activity.sessions),
            [total(BusyUnit::Cycles, 0), total(BusyUnit::Nanoseconds, 75)]
        );
        assert_eq!(activity.run_work(counted(RENDER)), EngineWork::Busy);
    }

    #[test]
    fn a_step_owns_the_sessions_whose_whole_life_lies_within_its_window() {
        let video = [(class(VIDEO), BusyValue::Counted(9))];
        let activity = EngineActivity::of(
            &[
                opened(1, 3),
                read(2, 3, &video),
                opened(4, 4),
                read(7, 4, &video),
                opened(8, 5),
                read(9, 5, &video),
            ],
            HostService::Absent,
        );
        let crossing = || Unplaced {
            session: 4,
            why: WhyUnplaced::CrossesWindow,
        };
        let first = activity.attribute(window(None, 3));
        assert_eq!((first.inside, first.unplaced), (vec![3], vec![]));
        let second = activity.attribute(window(Some(3), 6));
        assert_eq!((second.inside, second.unplaced), (vec![], vec![crossing()]));
        let third = activity.attribute(window(Some(6), 10));
        assert_eq!((third.inside, third.unplaced), (vec![5], vec![crossing()]));
    }

    #[test]
    fn a_session_that_crosses_the_window_of_a_step_leaves_it_unknown_and_never_busy() {
        let video = [(class(VIDEO), BusyValue::Counted(9))];
        let render = [(class(RENDER), BusyValue::Counted(2))];
        let activity = EngineActivity::of(
            &[
                opened(1, 3),
                read(5, 3, &video),
                opened(6, 4),
                read(7, 4, &render),
            ],
            HostService::Absent,
        );
        let crossed = activity.attribute(window(Some(4), 8));
        assert_eq!(
            activity.step_work(counted(VIDEO), &crossed),
            EngineWork::Unknown
        );
        assert_eq!(
            activity.step_work(counted(RENDER), &crossed),
            EngineWork::Busy,
            "a session inside the window proves the work of the step"
        );
    }

    #[test]
    fn the_counters_of_the_host_service_leave_the_work_of_each_step_unknown() {
        let video = [(class(VIDEO), BusyValue::Counted(9))];
        let host_log = [read(100, 3, &video)];
        let activity = EngineActivity::of(&[opened(1, 3)], HostService::Read(&host_log));
        assert_eq!(activity.run_work(counted(VIDEO)), EngineWork::Busy);
        let step = activity.attribute(window(None, 3));
        let host_clock = Unplaced {
            session: 3,
            why: WhyUnplaced::HostClock,
        };
        assert_eq!(step.unplaced, [host_clock]);
        assert_eq!(
            activity.step_work(counted(VIDEO), &step),
            EngineWork::Unknown
        );
        let before = activity.attribute(window(None, 0));
        assert_eq!(
            (before.inside, before.unplaced),
            (vec![], vec![]),
            "a session that the relay log shows opening after the window"
        );
    }

    #[test]
    fn the_plan_checks_the_whole_run_and_each_step_its_own_sessions() {
        let plan = Plan::parse(
            r#"
            busy_engines = ["render"]

            [[step]]
            name = "decode"
            action = "presented_device"
            busy_engines = ["video_decode"]

            [[step]]
            name = "scale"
            action = "presented_device"
            busy_engines = ["video_enhance", "video_decode"]
            "#,
        )
        .unwrap();
        let video = [(class(VIDEO), BusyValue::Counted(2))];
        let enhance = [(class(ENHANCE), BusyValue::Counted(3))];
        let activity = EngineActivity::of(
            &[
                opened(1, 3),
                read(2, 3, &video),
                opened(4, 4),
                read(5, 4, &enhance),
            ],
            HostService::Absent,
        );
        let decode = activity.attribute(window(None, 3));
        let scale = activity.attribute(window(Some(3), 6));
        let sessions_of = |step: &str| match step {
            "decode" => Some(&decode),
            _ => Some(&scale),
        };
        let check = |step: Option<&str>, engine, work| EngineCheck {
            step: step.map(str::to_owned),
            engine,
            work,
        };
        assert_eq!(
            engine_checks(&plan, Some(&activity), sessions_of),
            [
                check(None, counted(RENDER), EngineWork::Idle),
                check(Some("decode"), counted(VIDEO), EngineWork::Busy),
                check(Some("scale"), counted(ENHANCE), EngineWork::Busy),
                check(Some("scale"), counted(VIDEO), EngineWork::Idle),
            ]
        );
        let without_windows = engine_checks(&plan, Some(&activity), |_| None);
        let without_relay = engine_checks(&plan, None, sessions_of);
        assert!(
            without_windows[1..]
                .iter()
                .all(|check| check.work == EngineWork::Unknown)
        );
        assert!(
            without_relay
                .iter()
                .all(|check| check.work == EngineWork::Unknown)
        );
    }
}
