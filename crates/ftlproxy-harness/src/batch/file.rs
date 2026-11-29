// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ftlproxy_exec::Source;
use ftlproxy_residency::ResidencyKind;
use serde::{Deserialize, Serialize};

use super::error::BatchError;
use crate::booted::NoGuestToBoot;
use crate::evidence::{EvidenceFileError, read_json, write_json};
use crate::guests::Guests;
use crate::relay::Backend;
use crate::run::{CollectFailure, GuestSettings, Run, Setup};

pub(super) const BATCH_FILE: &str = "batch.json";
pub(super) const RAN_FILE: &str = "ran.json";

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Batch {
    pub(super) guests: PathBuf,
    pub(super) backend: Backend,
    pub(super) probe: PathBuf,
    pub(super) setup: BatchSetup,
    pub(super) plans: Vec<BatchPlan>,
}

impl Batch {
    pub(super) fn write_to_new_dir(&self, dir: &Path) -> Result<(), BatchError> {
        create_batch_dir(dir)?;
        write_json(&dir.join(BATCH_FILE), self).map_err(BatchError::BatchFileUnwritable)
    }
}

fn create_batch_dir(dir: &Path) -> Result<(), BatchError> {
    fs::create_dir(dir).map_err(|source| match source.kind() {
        ErrorKind::AlreadyExists => BatchError::BatchDirTaken(dir.to_owned()),
        _ => BatchError::BatchDirUncreatable {
            dir: dir.to_owned(),
            source,
        },
    })
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct BatchSetup {
    pub(super) kernel: String,
    pub(super) residency: ResidencyKind,
    pub(super) executor: Option<Source>,
}

impl BatchSetup {
    pub(super) fn of(setup: &Setup) -> BatchSetup {
        BatchSetup {
            kernel: setup.kernel.clone(),
            residency: setup.residency,
            executor: setup.executor.clone(),
        }
    }

    pub(super) fn run(
        &self,
        plan: &BatchPlan,
        guests: &Guests,
        evidence: &Path,
    ) -> Result<Run, NoGuestToBoot> {
        let setup = Setup {
            kernel: self.kernel.clone(),
            residency: self.residency,
            executor: self.executor.clone(),
            guest: plan.guest.clone(),
        };
        let module = (setup.guest_to_boot(guests)?)
            .module_from_manifest()
            .map(Path::to_owned);
        Ok(Run {
            setup,
            module,
            plan: plan.path.clone(),
            host_log: None,
            relay_socket: None,
            evidence: evidence.to_owned(),
        })
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct BatchPlan {
    pub(super) path: PathBuf,
    pub(super) guest: GuestSettings,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "result")]
pub(crate) enum PlanRun {
    Collected {
        plan: PathBuf,
        dir: PathBuf,
    },
    Failed {
        plan: PathBuf,
        dir: Option<PathBuf>,
        failure: CollectFailure,
    },
    NotRunAfterInterrupt {
        plan: PathBuf,
        dir: Option<PathBuf>,
    },
}

impl PlanRun {
    pub(super) fn plan(&self) -> &Path {
        match self {
            PlanRun::Collected { plan, .. }
            | PlanRun::Failed { plan, .. }
            | PlanRun::NotRunAfterInterrupt { plan, .. } => plan,
        }
    }

    pub(super) fn in_batch_dir(self, batch: &Path) -> PlanRun {
        match self {
            PlanRun::Collected { plan, dir } => PlanRun::Collected {
                plan,
                dir: batch.join(dir),
            },
            PlanRun::Failed { plan, dir, failure } => PlanRun::Failed {
                plan,
                dir: dir.map(|dir| batch.join(dir)),
                failure,
            },
            PlanRun::NotRunAfterInterrupt { plan, dir } => PlanRun::NotRunAfterInterrupt {
                plan,
                dir: dir.map(|dir| batch.join(dir)),
            },
        }
    }
}

pub(crate) fn plan_runs(
    batch: &Path,
) -> Result<Vec<(PathBuf, Option<PlanRun>)>, EvidenceFileError> {
    let Batch { plans, .. } = read_json(&batch.join(BATCH_FILE))?;
    let mut runs: Vec<PlanRun> = read_json(&batch.join(RAN_FILE))?;
    let plans = plans.into_iter().map(|plan| {
        let path = plan.path;
        let run = (runs.iter().position(|run| run.plan() == path))
            .map(|index| runs.remove(index).in_batch_dir(batch));
        (path, run)
    });
    Ok(plans.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_directory_is_new_and_has_a_parent() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("batch");
        create_batch_dir(&dir).unwrap();
        let taken = create_batch_dir(&dir).err();
        assert!(
            matches!(&taken, Some(BatchError::BatchDirTaken(taken)) if *taken == dir),
            "{taken:?}"
        );
        let orphan = root.path().join("missing/batch");
        let uncreatable = create_batch_dir(&orphan).err();
        assert!(
            matches!(
                &uncreatable,
                Some(BatchError::BatchDirUncreatable { dir, source })
                    if *dir == orphan && source.kind() == ErrorKind::NotFound
            ),
            "{uncreatable:?}"
        );
    }
}
