// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::{Path, PathBuf};

use ftlproxy_report::print_failure;

use super::error::{CheckError, RunDirUnnamed, RunUnjudged};
use super::file::{PlanRun, plan_runs};
use crate::console::{Finding, Outcome};
use crate::interrupts::Interrupt;
use crate::judge::{RunJudgement, VerdictDir, judge};
use crate::run::{CollectFailure, RunDir};

#[derive(clap::Args)]
pub(crate) struct CheckBatch {
    /// The directory of a batch that ran.
    batch: PathBuf,
}

impl CheckBatch {
    pub(crate) fn check(&self) -> Result<Outcome, CheckError> {
        let runs = plan_runs(&self.batch).map_err(CheckError::RunsUnreadable)?;
        let plans = judge_runs(&self.batch, runs);
        plans.iter().for_each(print_judged_plan);
        let unjudged = plans.iter().filter(|plan| plan.outcome().is_err()).count();
        if unjudged > 0 {
            return Err(CheckError::RunsUnjudged {
                unjudged,
                runs: plans.len(),
            });
        }
        Outcome::of_all(plans.iter().filter_map(|plan| plan.outcome().ok()))
            .ok_or(CheckError::NoPlans)
    }
}

fn print_judged_plan(judged: &JudgedPlan) {
    let plan = judged.plan.display();
    match &judged.judgement {
        PlanJudgement::Judged { run_dir, judgement } => {
            print!("{}", judgement.outcome_lines("", run_dir.display()));
        }
        PlanJudgement::WithoutEvidence { run_dir, state } => {
            let run_dir = (run_dir.as_ref())
                .map(|dir| format!(", in {}", dir.display()))
                .unwrap_or_default();
            let why = match state {
                PlanWithoutEvidence::RunFailed(failure) => failure.line(),
                PlanWithoutEvidence::NotRun => "it did not run".to_owned(),
                PlanWithoutEvidence::NotRunAfterInterrupt => {
                    "it did not run, since a person interrupted the command that ran the batch"
                        .to_owned()
                }
            };
            println!("{}: {plan}{run_dir}: {why}", state.outcome());
        }
        PlanJudgement::Unjudged { run_dir, error } => print_failure(run_dir.display(), error),
    }
}

pub(super) struct JudgedPlan {
    pub(super) plan: PathBuf,
    pub(super) judgement: PlanJudgement,
}

pub(super) enum PlanJudgement {
    Judged {
        run_dir: PathBuf,
        judgement: RunJudgement,
    },
    WithoutEvidence {
        run_dir: Option<PathBuf>,
        state: PlanWithoutEvidence,
    },
    Unjudged {
        run_dir: PathBuf,
        error: RunUnjudged,
    },
}

impl JudgedPlan {
    pub(super) fn outcome(&self) -> Result<Outcome, &RunUnjudged> {
        match &self.judgement {
            PlanJudgement::Judged { judgement, .. } => Ok(judgement.outcome),
            PlanJudgement::WithoutEvidence { state, .. } => Ok(state.outcome()),
            PlanJudgement::Unjudged { error, .. } => Err(error),
        }
    }
}

pub(super) fn judge_runs(
    batch: &Path,
    runs: impl IntoIterator<Item = (PathBuf, Option<PlanRun>)>,
) -> Vec<JudgedPlan> {
    let judge_plan = |(plan, run)| JudgedPlan {
        plan,
        judgement: match run {
            Some(PlanRun::Collected { dir, .. }) => match judge_run(batch, &dir) {
                Ok(judgement) => PlanJudgement::Judged {
                    run_dir: dir,
                    judgement,
                },
                Err(error) => PlanJudgement::Unjudged {
                    run_dir: dir,
                    error,
                },
            },
            Some(PlanRun::Failed { dir, failure, .. }) => PlanJudgement::WithoutEvidence {
                run_dir: dir,
                state: PlanWithoutEvidence::RunFailed(failure),
            },
            Some(PlanRun::NotRunAfterInterrupt { dir, .. }) => PlanJudgement::WithoutEvidence {
                run_dir: dir,
                state: PlanWithoutEvidence::NotRunAfterInterrupt,
            },
            None => PlanJudgement::WithoutEvidence {
                run_dir: None,
                state: PlanWithoutEvidence::NotRun,
            },
        },
    };
    runs.into_iter().map(judge_plan).collect()
}

fn judge_run(batch: &Path, run_dir: &Path) -> Result<RunJudgement, RunUnjudged> {
    let verdict_dir = verdict_dir(batch, run_dir).map_err(RunUnjudged::RunDirUnnamed)?;
    fs::create_dir_all(&verdict_dir).map_err(|source| RunUnjudged::VerdictDirUncreatable {
        dir: verdict_dir.clone(),
        source,
    })?;
    judge(RunDir(run_dir), VerdictDir(&verdict_dir)).map_err(RunUnjudged::Judge)
}

#[derive(Debug)]
pub(crate) enum PlanWithoutEvidence {
    RunFailed(CollectFailure),
    NotRun,
    NotRunAfterInterrupt,
}

impl PlanWithoutEvidence {
    pub(crate) fn outcome(&self) -> Outcome {
        match self {
            PlanWithoutEvidence::RunFailed(_) | PlanWithoutEvidence::NotRun => Outcome::Failed,
            PlanWithoutEvidence::NotRunAfterInterrupt => Finding::Interrupted.outcome(),
        }
    }
}

pub(crate) fn command_outcome(outcome: Outcome, interrupt: Option<Interrupt>) -> Outcome {
    match interrupt {
        Some(Interrupt) => outcome.and(PlanWithoutEvidence::NotRunAfterInterrupt.outcome()),
        None => outcome,
    }
}

pub(crate) fn verdict_dir(batch: &Path, run_dir: &Path) -> Result<PathBuf, RunDirUnnamed> {
    let name = (run_dir.file_name()).ok_or_else(|| RunDirUnnamed(run_dir.to_owned()))?;
    Ok(batch.join("verdicts").join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::file::RAN_FILE;
    use crate::batch::fixtures::write_batch;
    use crate::evidence::write_json;
    use crate::judge;
    use crate::run::{CollectError, CollectFailure};

    #[test]
    fn a_batch_passes_only_when_the_run_of_each_plan_passes() {
        let root = tempfile::tempdir().unwrap();
        let passed = judge::tests::run_dir(None);
        let plans = ["passed.toml", "failed.toml", "never.toml"].map(PathBuf::from);
        let runs = [
            PlanRun::Collected {
                plan: plans[0].clone(),
                dir: passed.path().to_owned(),
            },
            PlanRun::Failed {
                plan: plans[1].clone(),
                dir: None,
                failure: CollectFailure::of(&CollectError::NoProbe),
            },
        ];
        write_json(&root.path().join(RAN_FILE), &runs).unwrap();
        let check = CheckBatch {
            batch: root.path().to_owned(),
        };
        for (plans, outcome) in [
            (&plans[..1], Outcome::Passed),
            (&plans[..2], Outcome::Failed),
            (&[plans[0].clone(), plans[2].clone()][..], Outcome::Failed),
        ] {
            write_batch(root.path(), plans);
            assert_eq!(check.check().unwrap(), outcome);
        }
        let name = passed.path().file_name().unwrap();
        let verdict_dir = verdict_dir(root.path(), passed.path()).unwrap();
        assert_eq!(verdict_dir, root.path().join("verdicts").join(name));
        assert!(VerdictDir(&verdict_dir).verdict().exists());
        assert!(!VerdictDir(passed.path()).verdict().exists());
        write_batch(root.path(), &[]);
        let without_plans = check.check();
        assert!(
            matches!(without_plans, Err(CheckError::NoPlans)),
            "{without_plans:?}"
        );
        fs::remove_file(RunDir(passed.path()).collected()).unwrap();
        write_batch(root.path(), &plans[..1]);
        let unjudged = check.check();
        assert!(
            matches!(
                unjudged,
                Err(CheckError::RunsUnjudged {
                    unjudged: 1,
                    runs: 1
                })
            ),
            "{unjudged:?}"
        );
    }

    #[test]
    fn an_interrupt_leaves_a_command_at_least_incomplete() {
        use Outcome::{Failed, Incomplete, Passed};
        for (outcome, interrupt, of_command) in [
            (Passed, None, Passed),
            (Passed, Some(Interrupt), Incomplete),
            (Incomplete, Some(Interrupt), Incomplete),
            (Failed, Some(Interrupt), Failed),
        ] {
            assert_eq!(
                command_outcome(outcome, interrupt),
                of_command,
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn a_plan_not_run_after_an_interrupt_reads_back_from_ran_json_and_leaves_the_batch_incomplete()
    {
        let root = tempfile::tempdir().unwrap();
        let passed = judge::tests::run_dir(None);
        let plans = ["passed.toml", "after.toml"].map(PathBuf::from);
        let runs = [
            PlanRun::Collected {
                plan: plans[0].clone(),
                dir: passed.path().to_owned(),
            },
            PlanRun::NotRunAfterInterrupt {
                plan: plans[1].clone(),
                dir: Some("evidence/after".into()),
            },
        ];
        write_json(&root.path().join(RAN_FILE), &runs).unwrap();
        write_batch(root.path(), &plans);
        let read = plan_runs(root.path()).unwrap();
        let run_dir = root.path().join("evidence/after");
        let after = PlanRun::NotRunAfterInterrupt {
            plan: plans[1].clone(),
            dir: Some(run_dir.clone()),
        };
        assert_eq!(read[1], (plans[1].clone(), Some(after)));
        let judged = judge_runs(root.path(), read);
        assert!(matches!(
            &judged[1].judgement,
            PlanJudgement::WithoutEvidence {
                run_dir: Some(dir),
                state: PlanWithoutEvidence::NotRunAfterInterrupt
            } if *dir == run_dir
        ));
        let check = CheckBatch {
            batch: root.path().to_owned(),
        };
        assert_eq!(check.check().unwrap(), Outcome::Incomplete);
    }
}
