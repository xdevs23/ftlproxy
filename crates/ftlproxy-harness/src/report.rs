// SPDX-License-Identifier: GPL-3.0-only

mod error;
mod page;

use std::fmt::Write as _;
use std::fs;
use std::iter;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use self::error::{JudgedRunUnreadable, ReportError};
use crate::artifact::Artifact;
use crate::batch::{self, PlanRun, PlanWithoutEvidence, RunDirUnnamed};
use crate::console::Verdict;
use crate::evidence::read_json;
use crate::judge::VerdictDir;
use crate::run::{Inputs, RunDir};

#[derive(clap::Args)]
pub(crate) struct Report {
    /// The HTML file that receives the report, whose links are relative to its directory.
    #[arg(long)]
    output: PathBuf,
    /// A batch directory judged by `check-batch`. Repeatable; the report lists the plans in the
    /// order of the batches and of the plans in each.
    #[arg(required = true)]
    batches: Vec<PathBuf>,
}

impl Report {
    pub(crate) fn write(&self) -> Result<(), ReportError> {
        let output = std::path::absolute(&self.output).map_err(|source| {
            ReportError::OutputUnresolvable {
                output: self.output.clone(),
                source,
            }
        })?;
        let dir = (output.parent()).ok_or_else(|| ReportError::OutputUndirected(output.clone()))?;
        let dir = fs::canonicalize(dir).map_err(|source| ReportError::ReportDirUnresolvable {
            dir: dir.to_owned(),
            source,
        })?;
        let plans = read_plans(&self.batches, &dir)?;
        let page = page::render(&plans).into_string();
        fs::write(&output, page).map_err(|source| ReportError::Unwritable { output, source })
    }
}

struct PlanRuns {
    plan: String,
    runs: Vec<RunEvidence>,
}

struct RunEvidence {
    batch: String,
    state: RunState,
    logs: Vec<LinkedLog>,
}

enum RunState {
    Judged(Box<JudgedRun>),
    Unreadable(JudgedRunUnreadable),
    WithoutEvidence(PlanWithoutEvidence),
}

struct JudgedRun {
    inputs: Inputs,
    verdict: Verdict,
    files: Vec<LinkedArtifact>,
}

struct LinkedArtifact {
    artifact: Artifact,
    link: Option<String>,
}

#[derive(Clone, Copy)]
enum RunLog {
    Console,
    Kernel,
    Qemu,
    Relay,
    Inputs,
    Verdict,
}

impl RunLog {
    const ALL: [RunLog; 6] = [
        RunLog::Console,
        RunLog::Kernel,
        RunLog::Qemu,
        RunLog::Relay,
        RunLog::Inputs,
        RunLog::Verdict,
    ];

    fn file(self, run_dir: RunDir<'_>, verdict_dir: VerdictDir<'_>) -> PathBuf {
        match self {
            RunLog::Console => run_dir.console_log(),
            RunLog::Kernel => run_dir.kernel_log(),
            RunLog::Qemu => run_dir.qemu_log(),
            RunLog::Relay => run_dir.relay_output(),
            RunLog::Inputs => run_dir.inputs(),
            RunLog::Verdict => verdict_dir.verdict(),
        }
    }
}

struct LinkedLog {
    log: RunLog,
    link: String,
}

fn read_plans(batches: &[PathBuf], report_dir: &Path) -> Result<Vec<PlanRuns>, ReportError> {
    let mut plans: Vec<PlanRuns> = Vec::new();
    for batch in batches {
        let batch =
            fs::canonicalize(batch).map_err(|source| ReportError::BatchDirUnresolvable {
                batch: batch.clone(),
                source,
            })?;
        let batch_name = (batch.file_name())
            .ok_or_else(|| ReportError::BatchDirUnnamed(batch.clone()))?
            .to_string_lossy()
            .into_owned();
        let runs = batch::plan_runs(&batch).map_err(|source| ReportError::RunsUnreadable {
            batch: batch.clone(),
            source,
        })?;
        for (plan, run) in runs {
            let (run_dir, state) = match run {
                Some(PlanRun::Collected { dir, .. }) => {
                    let state = match read_judged(&batch, &dir, report_dir) {
                        Ok(judged) => RunState::Judged(Box::new(judged)),
                        Err(error) => RunState::Unreadable(error),
                    };
                    (Some(dir), state)
                }
                Some(PlanRun::Failed { dir, failure, .. }) => (
                    dir,
                    RunState::WithoutEvidence(PlanWithoutEvidence::RunFailed(failure)),
                ),
                Some(PlanRun::NotRunAfterInterrupt { dir, .. }) => (
                    dir,
                    RunState::WithoutEvidence(PlanWithoutEvidence::NotRunAfterInterrupt),
                ),
                None => (None, RunState::WithoutEvidence(PlanWithoutEvidence::NotRun)),
            };
            let logs = match &run_dir {
                Some(run_dir) => {
                    link_logs(&batch, run_dir, report_dir).map_err(ReportError::RunDirUnnamed)?
                }
                None => Vec::new(),
            };
            let run = RunEvidence {
                batch: batch_name.clone(),
                state,
                logs,
            };
            let plan = (plan.file_stem())
                .ok_or_else(|| ReportError::PlanUnnamed(plan.clone()))?
                .to_string_lossy()
                .into_owned();
            match plans.iter_mut().find(|runs| runs.plan == plan) {
                Some(runs) => runs.runs.push(run),
                None => plans.push(PlanRuns {
                    plan,
                    runs: vec![run],
                }),
            }
        }
    }
    Ok(plans)
}

fn read_judged(
    batch: &Path,
    run_dir: &Path,
    report_dir: &Path,
) -> Result<JudgedRun, JudgedRunUnreadable> {
    let verdict_dir =
        batch::verdict_dir(batch, run_dir).map_err(JudgedRunUnreadable::RunDirUnnamed)?;
    let inputs: Inputs =
        read_json(&RunDir(run_dir).inputs()).map_err(JudgedRunUnreadable::InputsUnreadable)?;
    let mut verdict: Verdict = read_json(&VerdictDir(&verdict_dir).verdict())
        .map_err(JudgedRunUnreadable::VerdictUnreadable)?;
    let out = RunDir(run_dir).share_out();
    let files = (std::mem::take(&mut verdict.artifacts).into_iter())
        .map(|artifact| {
            let file = out.join(&artifact.path);
            let link = file.is_file().then(|| link(report_dir, &file));
            LinkedArtifact { artifact, link }
        })
        .collect();
    Ok(JudgedRun {
        inputs,
        verdict,
        files,
    })
}

fn link_logs(
    batch: &Path,
    run_dir: &Path,
    report_dir: &Path,
) -> Result<Vec<LinkedLog>, RunDirUnnamed> {
    let verdict_dir = batch::verdict_dir(batch, run_dir)?;
    let logs = RunLog::ALL.into_iter().filter_map(|log| {
        let file = log.file(RunDir(run_dir), VerdictDir(&verdict_dir));
        file.is_file().then(|| LinkedLog {
            log,
            link: link(report_dir, &file),
        })
    });
    Ok(logs.collect())
}

fn link(dir: &Path, file: &Path) -> String {
    let dir: Vec<Component> = dir.components().collect();
    let file: Vec<Component> = file.components().collect();
    let shared = (dir.iter().zip(&file))
        .take_while(|(dir, file)| dir == file)
        .count();
    let up = iter::repeat_n(Component::ParentDir, dir.len() - shared);
    let segments = up.chain(file[shared..].iter().copied());
    let encoded: Vec<String> = segments
        .map(|segment| percent_encode(segment.as_os_str().as_bytes()))
        .collect();
    encoded.join("/")
}

fn percent_encode(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut encoded, &byte| {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            write!(encoded, "%{byte:02X}").expect("writing to a String never fails");
        }
        encoded
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use ftlproxy_residency::ResidencyKind;

    use super::*;
    use crate::batch::fixtures::write_batch;
    use crate::booted::BootedInputs;
    use crate::console::Outcome;
    use crate::evidence::write_json;
    use crate::guests::{Closure, GuestKernel};
    use crate::judge;
    use crate::qemu::MemoryMib;
    use crate::relay::RelayEnding;
    use crate::run::{CollectError, CollectFailure};
    use crate::transport::RelayObservation;

    #[test]
    fn a_link_is_relative_to_the_directory_of_the_report_and_percent_encoded() {
        let dir = Path::new("/evidence/reports");
        for (file, expected) in [
            ("/evidence/reports/a.png", "a.png"),
            (
                "/evidence/batch/out/frame 1.png",
                "../batch/out/frame%201.png",
            ),
            (
                "/other/javascript:x#y?z",
                "../../other/javascript%3Ax%23y%3Fz",
            ),
            ("/evidence/reports/sub/100%.log", "sub/100%25.log"),
        ] {
            assert_eq!(link(dir, Path::new(file)), expected, "{file}");
        }
        let name = Path::new(OsStr::from_bytes(b"/evidence/reports/\xff.png"));
        assert_eq!(link(dir, name), "%FF.png");
    }

    fn write_inputs(run_dir: &Path) {
        let inputs = Inputs {
            plan_sha256: String::new(),
            arguments: Vec::new(),
            guest_plan_sha256: String::new(),
            kernel_name: "k7_2".into(),
            kernel: GuestKernel {
                image: "bzImage".into(),
                initramfs: "initrd".into(),
            },
            guest: BootedInputs::Test {
                closure_name: "base".into(),
                closure: Closure {
                    image: "closure.erofs".into(),
                    profile: "profile".into(),
                },
                module_sha256: String::new(),
            },
            qemu: "qemu".into(),
            memory_mib: MemoryMib(2048),
            cpus: 4,
            residency: ResidencyKind::Direct,
            executor: Some("node:/dev/dri/renderD128".into()),
            snapshot_sha256: None,
            relay: None,
            probe: None,
        };
        write_json(&RunDir(run_dir).inputs(), &inputs).unwrap();
    }

    fn uncollected() -> CollectFailure {
        CollectFailure::of(&CollectError::NoProbe)
    }

    fn write_runs(root: &Path) -> PathBuf {
        let batch = root.join("batch");
        let plans = ["passed", "gone", "uncollected", "unjudged", "never"]
            .map(|plan| batch.join("plans").join(format!("{plan}.toml")));
        fs::create_dir_all(batch.join("evidence")).unwrap();
        write_batch(&batch, &plans);
        let mut ran = Vec::new();
        for plan in &plans[..4] {
            let name = plan.file_stem().unwrap();
            if name == "uncollected" {
                ran.push(PlanRun::Failed {
                    plan: plan.clone(),
                    dir: None,
                    failure: uncollected(),
                });
                continue;
            }
            let run_dir = batch.join("evidence").join(name);
            fs::rename(judge::tests::run_dir(None).keep(), &run_dir).unwrap();
            let frame = RunDir(&run_dir).share_out().join("frame.png");
            fs::write(&frame, "frame").unwrap();
            write_inputs(&run_dir);
            if name != "unjudged" {
                let verdict_dir = batch::verdict_dir(&batch, &run_dir).unwrap();
                fs::create_dir_all(&verdict_dir).unwrap();
                assert_eq!(
                    judge::judge(RunDir(&run_dir), VerdictDir(&verdict_dir))
                        .unwrap()
                        .outcome,
                    Outcome::Passed
                );
            }
            if name == "gone" {
                fs::remove_file(&frame).unwrap();
            }
            ran.push(PlanRun::Collected {
                plan: plan.clone(),
                dir: Path::new("evidence").join(name),
            });
        }
        write_json(&batch.join("ran.json"), &ran).unwrap();
        batch
    }

    #[test]
    fn the_report_keeps_every_plan_of_a_batch_and_links_only_the_files_that_exist() {
        let temporary = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temporary.path()).unwrap();
        let batch = write_runs(&root);
        let report_dir = root.join("report");
        fs::create_dir(&report_dir).unwrap();
        let plans = read_plans(&[batch], &report_dir).unwrap();
        let names: Vec<&str> = plans.iter().map(|plan| plan.plan.as_str()).collect();
        assert_eq!(
            names,
            ["passed", "gone", "uncollected", "unjudged", "never"]
        );
        let state = |index: usize| &plans[index].runs[0].state;
        let files = |index: usize| match state(index) {
            RunState::Judged(judged) => &judged.files,
            _ => panic!("the run of {} has a verdict", plans[index].plan),
        };
        let links = |index: usize| -> Vec<Option<&str>> {
            files(index)
                .iter()
                .map(|file| file.link.as_deref())
                .collect()
        };
        assert_eq!(links(0), [Some("../batch/evidence/passed/out/frame.png")]);
        assert_eq!(links(1), [None], "a file that is gone has no link");
        assert_eq!(files(1)[0].artifact.path, Path::new("frame.png"));
        assert!(matches!(
            state(2),
            RunState::WithoutEvidence(PlanWithoutEvidence::RunFailed(failure))
                if *failure == uncollected()
        ));
        assert!(matches!(
            state(3),
            RunState::Unreadable(JudgedRunUnreadable::VerdictUnreadable(_))
        ));
        assert!(matches!(
            state(4),
            RunState::WithoutEvidence(PlanWithoutEvidence::NotRun)
        ));
        let logs: Vec<&str> = (plans[0].runs[0].logs.iter())
            .map(|log| log.link.as_str())
            .collect();
        assert_eq!(
            logs,
            [
                "../batch/evidence/passed/inputs.json",
                "../batch/verdicts/passed/verdict.json",
            ]
        );
        assert!(plans[2].runs[0].logs.is_empty());
    }

    #[test]
    fn the_report_reads_the_verdict_of_a_batch_written_before_external_relays() {
        let report_dir = tempfile::tempdir().unwrap();
        let batch = judge::tests::batch_written_by_4d3473e();
        let plans = read_plans(&[batch], report_dir.path()).unwrap();
        let [PlanRuns { plan, runs }] = &plans[..] else {
            panic!("the batch has one plan");
        };
        assert_eq!(plan, "exec");
        let RunState::Judged(judged) = &runs[0].state else {
            panic!("the run of the plan has a verdict");
        };
        assert_eq!(judged.verdict.outcome, Outcome::Incomplete);
        assert_eq!(
            judged.verdict.relay,
            Some(RelayObservation::Spawned(RelayEnding::Exited(Some(0))))
        );
    }

    #[test]
    fn the_page_shows_every_plan_and_links_the_files_that_exist() {
        let temporary = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temporary.path()).unwrap();
        let batch = write_runs(&root);
        let output = root.join("report.html");
        let report = Report {
            output: output.clone(),
            batches: vec![batch],
        };
        report.write().unwrap();
        let page = fs::read_to_string(&output).unwrap();
        for plan in ["passed", "gone", "uncollected", "unjudged", "never"] {
            assert!(page.contains(plan), "{plan}");
        }
        assert!(page.contains(r#"href="batch/evidence/passed/out/frame.png""#));
        assert!(!page.contains("batch/evidence/gone/out/frame.png"));
    }
}
