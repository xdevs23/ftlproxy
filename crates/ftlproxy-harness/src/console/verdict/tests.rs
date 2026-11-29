// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;

use ftlproxy_core::EngineClass;
use ftlproxy_log::Event;
use ftlproxy_plan::{KernelLogRecord as _, Plan, PlanService, Requirement};

use super::*;
use crate::console::Ending;
use crate::engines::HostService;

use fixtures::{
    PLAN, counted, counted_class, denial, ending, observation, observed, record, relay_log, verdict,
};

mod fixtures;

#[test]
fn a_run_passes_with_one_ok_record_per_step() {
    let verdict = verdict(&[
        "[    1.000000] Run /init as init process",
        &record("a", true),
        &record("b", true),
    ]);
    assert_eq!(verdict.outcome, Outcome::Passed, "{verdict:?}");
    assert_eq!(verdict.seconds.init, Some(0.0));
    assert_eq!(verdict.seconds.first_record, Some(1.0));
}

#[test]
fn a_step_fails_without_exactly_one_ok_record() {
    let failed = verdict(&[&record("a", false), &record("b", true)]);
    let missing = verdict(&[&record("a", true)]);
    let twice = verdict(&[&record("a", true), &record("a", true), &record("b", true)]);
    for verdict in [failed, missing, twice] {
        assert_eq!(verdict.outcome, Outcome::Failed);
        assert!(!verdict.steps[0].ok || !verdict.steps[1].ok, "{verdict:?}");
    }
}

#[test]
fn a_run_fails_on_strange_records_and_fatal_lines() {
    let strange = verdict(&[&record("a", true), &record("b", true), &record("c", true)]);
    assert_eq!(strange.outcome, Outcome::Failed);
    assert_eq!(strange.unexpected.len(), 1);
    let fatal = verdict(&[
        &record("a", true),
        "[    3.000000] WARNING: CPU: 1 PID: 80 at drivers/gpu/drm/drm_drv.c:1 x+0x0/0x0",
        "[   14.000000] INFO: task sh:102 blocked for more than 10 seconds.",
        &record("b", true),
    ]);
    assert_eq!(fatal.outcome, Outcome::Failed);
    assert_eq!(fatal.fatal.len(), 2);
}

#[test]
fn a_plan_service_that_never_started_is_named_in_place_of_its_unrecorded_steps() {
    let boot = |invocation: Option<&str>| BootRecord {
        plan: PlanService {
            load: "loaded".into(),
            active: "inactive".into(),
            result: "success".into(),
            invocation: invocation.map(Into::into),
        },
        failed_units: vec!["missing.mount".into()],
        missing_dependencies: vec!["missing.service".into()],
    };
    let line = |boot: &BootRecord| {
        let line = boot.kmsg_line();
        format!("[    9.0] {}", line.trim_start_matches("<5>").trim_end())
    };
    let never_started = boot(None);
    let not_started = verdict(&[&line(&never_started)]);
    assert_eq!(
        not_started.findings,
        [Finding::PlanNotStarted(never_started)]
    );
    assert_eq!(not_started.outcome, Outcome::Failed);
    let json = serde_json::to_string(&not_started.findings).unwrap();
    let read: Vec<Finding> = serde_json::from_str(&json).unwrap();
    assert_eq!(read, not_started.findings, "{json}");
    let started = verdict(&[&record("a", true), &line(&boot(Some("5e1f")))]);
    assert_eq!(
        started.findings,
        [Finding::StepUnrecorded { step: "b".into() }]
    );
}

#[test]
fn a_run_with_skipped_steps_is_incomplete_unless_it_fails() {
    let plan = Plan::parse(PLAN).unwrap();
    let skipped = Skipped {
        step: "c".into(),
        requires: vec![Requirement::Replies],
    };
    for (b, outcome) in [(true, Outcome::Incomplete), (false, Outcome::Failed)] {
        let lines = [record("a", true), record("b", b)];
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let observed = Observed {
            observation: GuestObservation {
                skipped: vec![skipped.clone()],
                ..observation(&lines)
            },
            ..observed(&plan, &lines)
        };
        assert_eq!(Verdict::new(observed).outcome, outcome);
    }
}

#[test]
fn a_run_on_an_emulated_device_is_incomplete_unless_it_fails() {
    let plan = Plan::parse(PLAN).unwrap();
    let emulated: Source = "emulated:synthetic.json".parse().unwrap();
    for (b, outcome) in [(true, Outcome::Incomplete), (false, Outcome::Failed)] {
        let lines = [record("a", true), record("b", b)];
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let observed = Observed {
            executor: Some(&emulated),
            ..observed(&plan, &lines)
        };
        assert_eq!(Verdict::new(observed).outcome, outcome);
    }
}

#[test]
fn a_run_fails_when_its_relay_fails_and_is_incomplete_when_it_did_not_read_its_log() {
    let plan = Plan::parse(PLAN).unwrap();
    let lines = [record("a", true), record("b", true)];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    for (relay, outcome) in [
        (
            RelayObservation::Spawned(RelayEnding::Exited(Some(0))),
            Outcome::Passed,
        ),
        (
            RelayObservation::Spawned(RelayEnding::Exited(Some(1))),
            Outcome::Failed,
        ),
        (
            RelayObservation::Spawned(RelayEnding::Killed),
            Outcome::Failed,
        ),
        (RelayObservation::External, Outcome::Incomplete),
    ] {
        let observed = Observed {
            observation: GuestObservation {
                relay: Some(relay),
                ..observation(&lines)
            },
            ..observed(&plan, &lines)
        };
        let verdict = Verdict::new(observed);
        assert_eq!(verdict.outcome, outcome, "{verdict:?}");
    }
}

#[test]
fn a_run_fails_when_the_host_log_misses_a_session() {
    let plan = Plan::parse(PLAN).unwrap();
    let lines = [record("a", true), record("b", true)];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    for (missing, outcome) in [(vec![], Outcome::Passed), (vec![4], Outcome::Failed)] {
        let host_log = HostLog {
            sessions: [3, 4].into(),
            missing: missing.into_iter().collect(),
            devices: vec!["0000:09:00.0".into()],
            denied: Vec::new(),
        };
        let observed = Observed {
            host_log: Some(host_log),
            ..observed(&plan, &lines)
        };
        let verdict = Verdict::new(observed);
        assert_eq!(verdict.outcome, outcome, "{verdict:?}");
    }
}

#[test]
fn a_run_fails_when_the_host_policy_denied_a_call() {
    let plan = Plan::parse(PLAN).unwrap();
    let lines = [record("a", true), record("b", true)];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let host_log = HostLog {
        sessions: [3].into(),
        missing: BTreeSet::new(),
        devices: vec!["0000:09:00.0".into()],
        denied: vec![denial()],
    };
    let in_host_log = Observed {
        host_log: Some(host_log),
        ..observed(&plan, &lines)
    };
    assert_eq!(Verdict::new(in_host_log).outcome, Outcome::Failed);
    let in_backend_log = Observed {
        denied: vec![denial()],
        ..observed(&plan, &lines)
    };
    assert_eq!(Verdict::new(in_backend_log).outcome, Outcome::Failed);
}

#[test]
fn a_run_fails_when_the_relay_log_misses_an_event() {
    let plan = Plan::parse(PLAN).unwrap();
    let lines = [record("a", true), record("b", true)];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let observed = Observed {
        missing_events: vec![Expected::Call {
            nr: 0x45,
            engine: None,
        }],
        ..observed(&plan, &lines)
    };
    assert_eq!(Verdict::new(observed).outcome, Outcome::Failed);
}

#[test]
fn an_engine_class_required_busy_fails_the_run_when_idle_and_leaves_it_incomplete_when_unknown() {
    let plan = PLAN.replacen(
        "action.syncobj = \"/dev/null\"",
        "action.syncobj = \"/dev/null\"\nbusy_engines = [\"video_decode\"]",
        1,
    );
    let plan = Plan::parse(&plan).unwrap();
    let lines = [record("a", true), record("b", true)];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let (step, engine) = (
        Some("a".to_owned()),
        counted_class(EngineClass::VideoDecode),
    );
    let a_ends_at: i64 = 0;
    let before_a_ends = |seconds: i64| a_ends_at - seconds;
    let session = |busy| {
        let opened = Event::SessionOpened { session: 3 };
        vec![
            (before_a_ends(2), opened),
            (before_a_ends(1), counted(3, &[(engine, busy)])),
        ]
    };
    for (activity, findings, outcome) in [
        (Some(session(8)), vec![], Outcome::Passed),
        (
            Some(session(0)),
            vec![Finding::EngineIdle {
                step: step.clone(),
                engine,
            }],
            Outcome::Failed,
        ),
        (
            Some(
                [
                    session(0),
                    vec![(before_a_ends(1), Event::SessionOpened { session: 4 })],
                ]
                .concat(),
            ),
            vec![Finding::EngineWorkUnknown {
                step: step.clone(),
                engine,
            }],
            Outcome::Incomplete,
        ),
        (
            None,
            vec![Finding::EngineWorkUnknown {
                step: step.clone(),
                engine,
            }],
            Outcome::Incomplete,
        ),
    ] {
        let observed = Observed {
            engine_activity: activity
                .map(|events| EngineActivity::of(&relay_log(events), HostService::Absent)),
            ..observed(&plan, &lines)
        };
        let verdict = Verdict::new(observed);
        assert_eq!(verdict.findings, findings, "{verdict:?}");
        assert_eq!(verdict.outcome, outcome);
    }
}

#[test]
fn each_step_is_judged_on_the_busy_time_of_its_own_sessions() {
    let plan = PLAN.replace(
        "action.syncobj = \"/dev/null\"",
        "action.syncobj = \"/dev/null\"\nbusy_engines = [\"video_decode\"]",
    );
    let plan = Plan::parse(&plan).unwrap();
    let quiet_second = "";
    let lines = [
        quiet_second,
        quiet_second,
        &record("a", true),
        quiet_second,
        quiet_second,
        &record("b", true),
    ];
    let video = counted_class(EngineClass::VideoDecode);
    let activity = EngineActivity::of(
        &relay_log(vec![
            (0, Event::SessionOpened { session: 3 }),
            (
                1,
                counted(3, &[(video, 9), (counted_class(EngineClass::Render), 0)]),
            ),
            (3, Event::SessionOpened { session: 4 }),
            (
                4,
                counted(4, &[(video, 0), (counted_class(EngineClass::Render), 7)]),
            ),
        ]),
        HostService::Absent,
    );
    let observed = Observed {
        engine_activity: Some(activity),
        ..observed(&plan, &lines)
    };
    let verdict = Verdict::new(observed);
    let inside: Vec<Vec<u32>> = (verdict.steps.iter())
        .map(|step| step.sessions.as_ref().unwrap().inside.clone())
        .collect();
    assert_eq!(inside, [vec![3], vec![4]]);
    let work: Vec<EngineWork> = verdict
        .busy_engines
        .iter()
        .map(|check| check.work)
        .collect();
    assert_eq!(work, [EngineWork::Busy, EngineWork::Idle]);
    let idle = Finding::EngineIdle {
        step: Some("b".into()),
        engine: video,
    };
    assert_eq!(verdict.findings, [idle]);
    assert_eq!(verdict.outcome, Outcome::Failed);
}

#[test]
fn a_run_whose_vm_halted_fails_on_the_halt_and_not_on_the_kill_of_qemu() {
    let plan = Plan::parse(PLAN).unwrap();
    let lines = [record("a", true)];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let observed = Observed {
        observation: GuestObservation {
            ending: Ending {
                halted: Some(RunState::InternalError),
                exit_status: None,
                ..ending()
            },
            ..observation(&lines)
        },
        ..observed(&plan, &lines)
    };
    let verdict = Verdict::new(observed);
    assert_eq!(
        verdict.findings,
        [
            Finding::StepUnrecorded { step: "b".into() },
            Finding::VmHalted {
                state: RunState::InternalError
            }
        ]
    );
}

#[test]
fn a_run_that_a_person_ended_is_incomplete_with_the_steps_it_did_not_reach() {
    let plan = Plan::parse(PLAN).unwrap();
    let lines = [record("a", true)];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let observed = Observed {
        observation: GuestObservation {
            ending: Ending {
                interrupted: true,
                ..ending()
            },
            ..observation(&lines)
        },
        ..observed(&plan, &lines)
    };
    let verdict = Verdict::new(observed);
    assert_eq!(verdict.findings, [Finding::Interrupted]);
    assert_eq!(verdict.outcome, Outcome::Incomplete);
    assert!(!verdict.steps[1].ok);
}

#[test]
fn a_verdict_of_a_guest_that_had_a_time_limit_still_reads() {
    let findings: Vec<Finding> = serde_json::from_str(r#"[{"finding": "timed_out"}]"#).unwrap();
    assert_eq!(findings, [Finding::TimedOut]);
}

#[test]
fn a_run_that_acts_on_the_vm_fails_if_it_never_did() {
    let plan = Plan::parse(PLAN).unwrap();
    let lines = [record("a", true), record("b", true)];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    for (vm_actions, outcome) in [(Some(0), Outcome::Failed), (Some(2), Outcome::Passed)] {
        let observed = Observed {
            observation: GuestObservation {
                vm_actions,
                ..observation(&lines)
            },
            ..observed(&plan, &lines)
        };
        assert_eq!(Verdict::new(observed).outcome, outcome);
    }
}

#[test]
fn a_verdict_records_its_findings_and_takes_its_outcome_from_them() {
    let plan = format!("{PLAN}\n[[step]]\nname = \"c\"\naction.syncobj = \"/dev/null\"\n");
    let plan = Plan::parse(&plan).unwrap();
    let lines = [
        record("a", true),
        record("a", true),
        record("b", false),
        record("d", true),
    ];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let emulated: Source = "emulated:synthetic.json".parse().unwrap();
    let skipped = Skipped {
        step: "e".into(),
        requires: vec![Requirement::Work],
    };
    let observed = Observed {
        executor: Some(&emulated),
        observation: GuestObservation {
            skipped: vec![skipped.clone()],
            relay: Some(RelayObservation::Spawned(RelayEnding::Killed)),
            vm_actions: Some(0),
            ..observation(&lines)
        },
        missing_events: vec![Expected::SessionClosed],
        ..observed(&plan, &lines)
    };
    let verdict = Verdict::new(observed);
    let findings = [
        Finding::StepRecordedRepeatedly {
            step: "a".into(),
            records: 2,
        },
        Finding::StepFailed { step: "b".into() },
        Finding::StepUnrecorded { step: "c".into() },
        Finding::StepSkipped(skipped),
        Finding::Emulated,
        Finding::UnexpectedRecord { step: "d".into() },
        Finding::RelayKilled,
        Finding::EventsMissingFromRelayLog { count: 1 },
        Finding::VmNotActedOn,
    ];
    assert_eq!(verdict.findings, findings);
    assert_eq!(verdict.outcome, Outcome::Failed);
    let json = serde_json::to_string(&verdict.findings).unwrap();
    let read: Vec<Finding> = serde_json::from_str(&json).unwrap();
    assert_eq!(read, findings, "{json}");
}
