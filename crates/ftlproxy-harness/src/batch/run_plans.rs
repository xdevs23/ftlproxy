// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use super::check::command_outcome;
use super::error::BatchError;
use super::file::PlanRun;
use super::plans::PlanFiles;
use super::tools::BatchTools;
use crate::console::Outcome;
use crate::interrupts::{Blocked, while_blocked};
use crate::run::Setup;
use crate::sockets::create_temporary_parent;

#[derive(clap::Args)]
pub(crate) struct RunPlans {
    #[command(flatten)]
    setup: Setup,
    #[command(flatten)]
    plan_files: PlanFiles,
    /// The new batch directory, which receives the batch file, `ran.json` and the run directory
    /// of each plan in `evidence/`.
    #[arg(long)]
    batch_dir: PathBuf,
}

impl RunPlans {
    pub(crate) fn run(&self) -> Result<Outcome, BatchError> {
        let tools = BatchTools::from_environment()?;
        let batch = tools.batch(&self.setup, &self.plan_files)?;
        batch.write_to_new_dir(&self.batch_dir)?;
        let socket_parent = create_temporary_parent().map_err(BatchError::SocketsUnplaced)?;
        let run_tools = tools.into_run_tools();
        let Blocked {
            work: runs,
            interrupt,
        } = while_blocked(|interrupts| {
            batch.run(
                &run_tools,
                &self.batch_dir,
                socket_parent.path(),
                interrupts,
            )
        })
        .map_err(BatchError::Interrupts)?;
        let runs = runs?;
        let failed = runs
            .iter()
            .filter(|run| matches!(run, PlanRun::Failed { .. }));
        match failed.count() {
            0 => Ok(command_outcome(Outcome::Passed, interrupt)),
            failed => Err(BatchError::RunsUncollected {
                failed,
                runs: runs.len(),
            }),
        }
    }
}
