// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::{fmt, fs, io};

use ftlproxy_exec::Source;
use ftlproxy_plan::Plan;
use ftlproxy_report::NextStep;
use serde::{Deserialize, Serialize};

use crate::artifact::{ArtifactError, list_artifacts};
use crate::console::{GuestObservation, Observed, Outcome, Skipped, Verdict};
use crate::engines::{EngineActivity, HostService};
use crate::evidence::{EvidenceFileError, read_json, write_json};
use crate::next_step::FILE_DIR_WRITABLE;
use crate::relay::{self, HostLog, LogsUnreadable, RunLog};
use crate::run::RunDir;
use crate::transport::RelayObservation;

#[derive(Clone, Copy, Debug)]
pub(crate) struct VerdictDir<'a>(pub &'a Path);

impl VerdictDir<'_> {
    pub(crate) fn verdict(self) -> PathBuf {
        self.0.join("verdict.json")
    }

    fn host_log(self) -> PathBuf {
        self.0.join("host-log.jsonl")
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Collected {
    pub observation: GuestObservation,
    pub executor: Option<Source>,
    pub host_log: Option<HostLogSource>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct HostLogSource {
    pub dir: PathBuf,
    pub since: SystemTime,
}

impl Collected {
    pub(crate) fn write(&self, dir: RunDir<'_>) -> Result<(), EvidenceFileError> {
        write_json(&dir.collected(), self)
    }
}

#[derive(Debug)]
pub(crate) enum JudgeError {
    CollectedUnreadable(EvidenceFileError),
    PlanUnreadable {
        plan: PathBuf,
        source: io::Error,
    },
    PlanInvalid {
        plan: PathBuf,
        source: toml::de::Error,
    },
    RelayLogUnreadable(LogsUnreadable),
    HostLogUnreadable(LogsUnreadable),
    HostLogUnserializable {
        file: PathBuf,
        source: serde_json::Error,
    },
    HostLogUnwritable {
        file: PathBuf,
        source: io::Error,
    },
    ArtifactsUnlisted(ArtifactError),
    VerdictUnwritable(EvidenceFileError),
}

impl fmt::Display for JudgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JudgeError::CollectedUnreadable(_) => f.write_str("cannot read what the run collected"),
            JudgeError::PlanUnreadable { plan: path, .. }
            | JudgeError::PlanInvalid { plan: path, .. }
            | JudgeError::HostLogUnserializable { file: path, .. }
            | JudgeError::HostLogUnwritable { file: path, .. } => write!(f, "{}", path.display()),
            JudgeError::RelayLogUnreadable(_) => f.write_str("cannot read the log of the relay"),
            JudgeError::HostLogUnreadable(_) => {
                f.write_str("cannot read the logs of the host service")
            }
            JudgeError::ArtifactsUnlisted(_) => {
                f.write_str("cannot list the files of the share out")
            }
            JudgeError::VerdictUnwritable(_) => f.write_str("cannot write the verdict"),
        }
    }
}

impl Error for JudgeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            JudgeError::CollectedUnreadable(error) | JudgeError::VerdictUnwritable(error) => {
                Some(error)
            }
            JudgeError::PlanUnreadable { source, .. }
            | JudgeError::HostLogUnwritable { source, .. } => Some(source),
            JudgeError::PlanInvalid { source, .. } => Some(source),
            JudgeError::HostLogUnserializable { source, .. } => Some(source),
            JudgeError::RelayLogUnreadable(error) | JudgeError::HostLogUnreadable(error) => {
                Some(error)
            }
            JudgeError::ArtifactsUnlisted(error) => Some(error),
        }
    }
}

impl NextStep for JudgeError {
    fn next_step(&self) -> &'static str {
        match self {
            JudgeError::CollectedUnreadable(error) | JudgeError::VerdictUnwritable(error) => {
                error.next_step()
            }
            JudgeError::PlanUnreadable { .. } => {
                "check that the share in of the run directory still holds the plan that the guest ran"
            }
            JudgeError::PlanInvalid { .. } => {
                "check that a harness of this tree wrote the plan in the share in of the run directory"
            }
            JudgeError::RelayLogUnreadable(error) | JudgeError::HostLogUnreadable(error) => {
                error.next_step()
            }
            JudgeError::HostLogUnserializable { .. } => {
                "this is a defect of the harness: keep the logs of the host service, one line of which it read and cannot write back as JSON"
            }
            JudgeError::HostLogUnwritable { .. } => FILE_DIR_WRITABLE,
            JudgeError::ArtifactsUnlisted(error) => error.next_step(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct RunJudgement {
    pub outcome: Outcome,
    pub skipped: Vec<Skipped>,
}

impl RunJudgement {
    pub(crate) fn outcome_lines(&self, indent: &str, run: impl Display) -> impl Display {
        fmt::from_fn(move |f| {
            for step in &self.skipped {
                writeln!(f, "{indent}skipped {step}")?;
            }
            writeln!(f, "{indent}{}: {run}", self.outcome)
        })
    }
}

pub(crate) fn judge(
    run_dir: RunDir<'_>,
    verdict_dir: VerdictDir<'_>,
) -> Result<RunJudgement, JudgeError> {
    let collected: Collected =
        read_json(&run_dir.collected()).map_err(JudgeError::CollectedUnreadable)?;
    let plan_file = run_dir.guest_plan();
    let plan_text =
        fs::read_to_string(&plan_file).map_err(|source| JudgeError::PlanUnreadable {
            plan: plan_file.clone(),
            source,
        })?;
    let plan = Plan::parse(&plan_text).map_err(|source| JudgeError::PlanInvalid {
        plan: plan_file,
        source,
    })?;
    let relay_log = match collected.observation.relay {
        Some(RelayObservation::Spawned(_)) => Some(
            relay::read_relay_log(&run_dir.relay_log_dir())
                .map_err(JudgeError::RelayLogUnreadable)?,
        ),
        Some(RelayObservation::External) | None => None,
    };
    let relay_records = relay_log.as_deref().unwrap_or_default();
    let missing_events = relay::missing_events(relay_records, &plan);
    let run_log = (collected.host_log.as_ref())
        .map(|source| relay::read_host_log(relay_records, &source.dir, source.since))
        .transpose()
        .map_err(JudgeError::HostLogUnreadable)?;
    let host_service = match &run_log {
        Some(run_log) => HostService::Read(&run_log.records),
        None if collected.executor.as_ref().is_some_and(Source::is_remote) => {
            HostService::LogUnread
        }
        None => HostService::Absent,
    };
    let denied = relay::denials(relay_records);
    let engine_activity =
        (relay_log.as_deref()).map(|relay_log| EngineActivity::of(relay_log, host_service));
    let host_log = run_log
        .map(|run_log| write_host_log(run_log, verdict_dir))
        .transpose()?;
    let verdict = Verdict::new(Observed {
        plan: &plan,
        executor: collected.executor.as_ref(),
        observation: collected.observation,
        denied,
        host_log,
        missing_events,
        engine_activity,
        artifacts: list_artifacts(&run_dir.share_out()).map_err(JudgeError::ArtifactsUnlisted)?,
    });
    write_json(&verdict_dir.verdict(), &verdict).map_err(JudgeError::VerdictUnwritable)?;
    Ok(RunJudgement {
        outcome: verdict.outcome,
        skipped: verdict.skipped,
    })
}

fn write_host_log(run_log: RunLog, verdict_dir: VerdictDir<'_>) -> Result<HostLog, JudgeError> {
    let file = verdict_dir.host_log();
    let mut text = String::new();
    for record in &run_log.records {
        let line =
            serde_json::to_string(record).map_err(|source| JudgeError::HostLogUnserializable {
                file: file.clone(),
                source,
            })?;
        text.push_str(&line);
        text.push('\n');
    }
    fs::write(&file, text).map_err(|source| JudgeError::HostLogUnwritable { file, source })?;
    Ok(run_log.host_log)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use ftlproxy_core::EngineClass;
    use ftlproxy_log::{
        BusyCounter, BusyUnit, BusyValue, CountedClass, CountedEngine, EngineCounters, Event,
        ReadError, Record as LogRecord,
    };
    use ftlproxy_plan::{Record, Requirement};
    use time::OffsetDateTime;

    use super::*;
    use crate::console::{Console, Ending, Received};
    use crate::engines::{EngineTotal, totals};
    use crate::relay::RelayEnding;

    fn write_log(dir: &Path, events: &[Event]) {
        fs::create_dir_all(dir).unwrap();
        let lines: Vec<String> = events
            .iter()
            .map(|event| {
                let record = LogRecord {
                    time: OffsetDateTime::UNIX_EPOCH,
                    event: event.clone(),
                };
                serde_json::to_string(&record).unwrap()
            })
            .collect();
        fs::write(dir.join("xe-1-1.jsonl"), lines.join("\n")).unwrap();
    }

    pub(crate) fn run_dir(host_log: Option<&Path>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let run = RunDir(dir.path());
        for share in [run.share_in(), run.share_out(), run.relay_log_dir()] {
            fs::create_dir_all(share).unwrap();
        }
        let plan = Plan::parse("[[step]]\nname = \"a\"\naction.syncobj = \"/dev/null\"\n").unwrap();
        fs::write(run.guest_plan(), plan.to_toml().unwrap()).unwrap();
        let after_every_log_record = OffsetDateTime::UNIX_EPOCH + time::Duration::SECOND;
        let console = Console {
            records: vec![Received {
                record: Record {
                    step: "a".into(),
                    ok: true,
                },
                received: after_every_log_record,
            }],
            ..Console::default()
        };
        Collected {
            observation: GuestObservation {
                skipped: Vec::new(),
                console,
                ending: Ending {
                    interrupted: false,
                    halted: None,
                    exit_status: Some(0),
                    total: Duration::from_secs(9),
                },
                relay: Some(RelayObservation::Spawned(RelayEnding::Exited(Some(0)))),
                vm_actions: None,
            },
            executor: Some("node:/dev/dri/renderD128".parse().unwrap()),
            host_log: host_log.map(|dir| HostLogSource {
                dir: dir.to_owned(),
                since: SystemTime::UNIX_EPOCH,
            }),
        }
        .write(run)
        .unwrap();
        dir
    }

    #[test]
    fn a_collected_run_is_judged_from_its_run_directory_into_another() {
        let host = tempfile::tempdir().unwrap();
        write_log(host.path(), &[Event::SessionOpened { session: 3 }]);
        let dir = run_dir(Some(host.path()));
        let (run, verdicts) = (RunDir(dir.path()), tempfile::tempdir().unwrap());
        let verdict_dir = VerdictDir(verdicts.path());
        write_log(&run.relay_log_dir(), &[Event::SessionOpened { session: 3 }]);
        fs::write(run.share_out().join("frame.png"), "frame").unwrap();
        assert_eq!(judge(run, verdict_dir).unwrap().outcome, Outcome::Passed);
        let verdict: Verdict = read_json(&verdict_dir.verdict()).unwrap();
        let paths: Vec<&Path> = (verdict.artifacts.iter())
            .map(|artifact| artifact.path.as_path())
            .collect();
        assert_eq!(paths, [Path::new("frame.png")]);
        assert!(verdict_dir.host_log().exists());
        assert!(!VerdictDir(dir.path()).verdict().exists());
    }

    #[test]
    fn the_engine_work_of_a_run_counts_the_busy_time_that_its_host_log_records() {
        let host = tempfile::tempdir().unwrap();
        let video = CountedEngine::Class(CountedClass::try_from(EngineClass::VideoDecode).unwrap());
        let counted = Event::EngineBusy {
            session: 3,
            counters: EngineCounters::Read {
                counters: vec![BusyCounter {
                    engine: video.clone(),
                    unit: BusyUnit::Cycles,
                    value: BusyValue::Counted(5),
                }],
            },
        };
        write_log(host.path(), &[Event::SessionOpened { session: 3 }, counted]);
        let dir = run_dir(Some(host.path()));
        let run = RunDir(dir.path());
        write_log(&run.relay_log_dir(), &[Event::SessionOpened { session: 3 }]);
        let judgement = judge(run, VerdictDir(dir.path())).unwrap();
        assert_eq!(judgement.outcome, Outcome::Passed);
        let verdict: Verdict = read_json(&VerdictDir(dir.path()).verdict()).unwrap();
        let activity = verdict.engine_activity.unwrap();
        let counted_by_host = EngineTotal {
            engine: video,
            unit: BusyUnit::Cycles,
            busy: 5,
        };
        assert_eq!(totals(&activity.sessions), [counted_by_host]);
    }

    pub(crate) fn batch_written_by_4d3473e() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/batch-written-by-4d3473e")
    }

    #[test]
    fn a_run_written_before_external_relays_is_judged_with_the_relay_that_it_started() {
        let run_dir =
            batch_written_by_4d3473e().join("evidence/20261123T205933Z-exec-emulated-k7_2");
        let verdicts = tempfile::tempdir().unwrap();
        let verdict_dir = VerdictDir(verdicts.path());
        assert_eq!(
            judge(RunDir(&run_dir), verdict_dir).unwrap().outcome,
            Outcome::Incomplete
        );
        let verdict: Verdict = read_json(&verdict_dir.verdict()).unwrap();
        assert_eq!(
            verdict.relay,
            Some(RelayObservation::Spawned(RelayEnding::Exited(Some(0))))
        );
    }

    #[test]
    fn a_run_fails_when_the_relay_that_ran_its_calls_denied_one() {
        let dir = run_dir(None);
        let denied = Event::CallDenied {
            session: 3,
            nr: 0x45,
            selector: None,
            denied: "the call breaks a rule".into(),
        };
        let events = [Event::SessionOpened { session: 3 }, denied];
        write_log(&RunDir(dir.path()).relay_log_dir(), &events);
        let judged = judge(RunDir(dir.path()), VerdictDir(dir.path()));
        assert_eq!(judged.unwrap().outcome, Outcome::Failed);
    }

    #[test]
    fn the_lines_of_a_judgement_give_each_skipped_step_before_the_outcome() {
        let judgement = RunJudgement {
            outcome: Outcome::Incomplete,
            skipped: vec![Skipped {
                step: "c".into(),
                requires: vec![Requirement::Replies],
            }],
        };

        assert_eq!(
            judgement.outcome_lines("  ", "runs/a").to_string(),
            "  skipped \"c\", which requires replies\n  incomplete: runs/a\n"
        );
    }

    #[test]
    fn a_run_whose_log_has_a_malformed_line_cannot_be_judged_and_names_the_line() {
        let dir = run_dir(None);
        let log = RunDir(dir.path()).relay_log_dir().join("xe-1-1.jsonl");
        fs::write(&log, "not a record\n").unwrap();
        let error = judge(RunDir(dir.path()), VerdictDir(dir.path())).unwrap_err();
        assert!(
            matches!(
                &error,
                JudgeError::RelayLogUnreadable(LogsUnreadable::Log(ReadError::Malformed {
                    path,
                    line: 1,
                    ..
                })) if *path == log
            ),
            "{error:?}"
        );
    }

    #[test]
    fn a_run_without_what_it_collected_cannot_be_judged() {
        let dir = run_dir(None);
        fs::remove_file(RunDir(dir.path()).collected()).unwrap();
        let unjudged = judge(RunDir(dir.path()), VerdictDir(dir.path()));
        assert!(
            matches!(unjudged, Err(JudgeError::CollectedUnreadable(_))),
            "{unjudged:?}"
        );
    }
}
