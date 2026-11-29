// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::Path;

use super::error::BatchError;
use super::file::{Batch, BatchPlan, PlanRun, RAN_FILE};
use crate::evidence::write_json_atomically;
use crate::guests::Tools;
use crate::interrupts::PendingInterrupts;
use crate::run::{CollectFailure, CollectOutcome, Uncollected};

impl Batch {
    pub(super) fn run(
        &self,
        tools: &Tools,
        dir: &Path,
        socket_parent: &Path,
        interrupts: &PendingInterrupts,
    ) -> Result<Vec<PlanRun>, BatchError> {
        let dir = fs::canonicalize(dir).map_err(|source| BatchError::BatchDirUnresolvable {
            dir: dir.to_owned(),
            source,
        })?;
        let evidence = dir.join("evidence");
        fs::create_dir(&evidence).map_err(|source| BatchError::EvidenceDirUncreatable {
            dir: evidence.clone(),
            source,
        })?;
        let collect = |plan: &BatchPlan| {
            let run =
                (self.setup.run(plan, &tools.guests, &evidence)).map_err(|error| Uncollected {
                    dir: None,
                    error: Box::new(error.into()),
                })?;
            run.collect(tools, socket_parent, interrupts)
        };
        let runs = collect_runs(&self.plans, &dir, collect)?;
        Ok(runs.into_iter().map(|run| run.in_batch_dir(&dir)).collect())
    }
}

fn collect_runs(
    plans: &[BatchPlan],
    dir: &Path,
    mut collect: impl FnMut(&BatchPlan) -> Result<CollectOutcome, Uncollected>,
) -> Result<Vec<PlanRun>, BatchError> {
    let in_batch = |run_dir: &Path| {
        (run_dir.strip_prefix(dir).map(Path::to_owned))
            .map_err(|_outside| BatchError::RunDirOutsideBatch(run_dir.to_owned()))
    };
    let mut runs = Vec::new();
    for plan in plans {
        runs.push(match collect(plan) {
            Ok(CollectOutcome::NotBootedAfterInterrupt { dir }) => {
                println!("{}: not run after the interrupt", plan.path.display());
                PlanRun::NotRunAfterInterrupt {
                    plan: plan.path.clone(),
                    dir: dir.as_deref().map(in_batch).transpose()?,
                }
            }
            Ok(CollectOutcome::Collected(run_dir)) => {
                println!("collected {}", run_dir.display());
                PlanRun::Collected {
                    plan: plan.path.clone(),
                    dir: in_batch(&run_dir)?,
                }
            }
            Err(Uncollected { dir, error }) => {
                let failure = CollectFailure::of(&error);
                eprintln!("{}: {}", plan.path.display(), failure.line());
                PlanRun::Failed {
                    plan: plan.path.clone(),
                    dir: dir.as_deref().map(in_batch).transpose()?,
                    failure,
                }
            }
        });
        write_json_atomically(&dir.join(RAN_FILE), &runs).map_err(BatchError::RanUnwritable)?;
    }
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::PathBuf;

    use super::*;
    use crate::batch::fixtures::setup;
    use crate::evidence::read_json;
    use crate::run::CollectError;

    fn plans<const N: usize>(root: &Path, paths: [&str; N]) -> [BatchPlan; N] {
        let guest = setup(root).guest;
        paths.map(|path| BatchPlan {
            path: path.into(),
            guest: guest.clone(),
        })
    }

    fn run_dir(root: &Path, plan: &BatchPlan) -> PathBuf {
        root.join(plan.path.file_stem().unwrap())
    }

    #[test]
    fn each_plan_runs_even_after_one_failed_and_ran_json_follows_every_run() {
        let root = tempfile::tempdir().unwrap();
        let ran = root.path().join(RAN_FILE);
        let plans = plans(root.path(), ["first.toml", "second.toml", "third.toml"]);
        let probe_unstartable = || CollectError::ProbeUnstartable(io::Error::other("no probe"));
        let mut collected = Vec::new();
        let collect = |plan: &BatchPlan| {
            let dir = run_dir(root.path(), plan);
            let plan = plan.path.as_path();
            let earlier: Vec<PlanRun> = if collected.is_empty() {
                Vec::new()
            } else {
                read_json(&ran).unwrap()
            };
            assert_eq!(earlier.len(), collected.len(), "ran.json before {plan:?}");
            collected.push(plan.to_owned());
            match plan.to_str() {
                Some("second.toml") => Err(Uncollected {
                    dir: Some(dir),
                    error: Box::new(probe_unstartable()),
                }),
                _ => Ok(CollectOutcome::Collected(dir)),
            }
        };
        let runs = collect_runs(&plans, root.path(), collect).unwrap();
        let expected = [
            PlanRun::Collected {
                plan: plans[0].path.clone(),
                dir: "first".into(),
            },
            PlanRun::Failed {
                plan: plans[1].path.clone(),
                dir: Some("second".into()),
                failure: CollectFailure::of(&probe_unstartable()),
            },
            PlanRun::Collected {
                plan: plans[2].path.clone(),
                dir: "third".into(),
            },
        ];
        assert_eq!(runs, expected);
        assert_eq!(read_json::<Vec<PlanRun>>(&ran).unwrap(), expected);
    }

    #[test]
    fn ran_json_names_the_run_directory_of_a_plan_that_booted_no_guest_after_an_interrupt() {
        let root = tempfile::tempdir().unwrap();
        let plans = plans(root.path(), ["prepared.toml", "after.toml"]);
        let collect = |plan: &BatchPlan| {
            let dir = (plan.path == plans[0].path).then(|| run_dir(root.path(), plan));
            Ok(CollectOutcome::NotBootedAfterInterrupt { dir })
        };
        let runs = collect_runs(&plans, root.path(), collect).unwrap();
        let expected = [
            PlanRun::NotRunAfterInterrupt {
                plan: plans[0].path.clone(),
                dir: Some("prepared".into()),
            },
            PlanRun::NotRunAfterInterrupt {
                plan: plans[1].path.clone(),
                dir: None,
            },
        ];
        assert_eq!(runs, expected);
        let ran: Vec<PlanRun> = read_json(&root.path().join(RAN_FILE)).unwrap();
        assert_eq!(ran, expected);
    }
}
