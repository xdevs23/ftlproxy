// SPDX-License-Identifier: GPL-3.0-only

mod declaration;
mod driver_batches;
mod error;
mod executor;
#[cfg(test)]
mod fixtures;
mod render_node_next_step;

use std::collections::BTreeSet;
use std::env;
use std::io::{self, Write};
use std::path::Path;

use ftlproxy_render_nodes::KernelDevices;
use ftlproxy_report::write_failure;
use tempfile::TempDir;

use self::declaration::{BatchName, Declaration};
use self::driver_batches::{DriverBatches, NotForDriver};
use self::error::EndUnwritable;
pub(crate) use self::error::GpuCheckError;
use self::executor::HostExecutor;
use super::check::{JudgedPlan, PlanJudgement, PlanWithoutEvidence, command_outcome, judge_runs};
use super::error::BatchError;
use super::file::{Batch, PlanRun};
use super::tools::BatchTools;
use crate::console::Outcome;
use crate::evidence::utc_now_for_dir_name;
use crate::interrupts::{Blocked, Interrupt, while_blocked};
use crate::program_name;
use crate::sockets::SocketPaths;

const DECLARATION_PATH: &str = "tests/gpu-check.toml";

#[derive(clap::Args)]
pub(crate) struct GpuCheck {
    /// The executor of every run. Without it, the check runs on the render node of this machine,
    /// if it has exactly one. `node:<render node>` selects one of several, and
    /// `emulated:<snapshot>`, such as `emulated:tests/snapshots/small-vram.json`, runs the check
    /// without a GPU.
    #[arg(long)]
    executor: Option<HostExecutor>,
}

struct CheckedBatch<'a> {
    name: &'a BatchName,
    plans: Result<Vec<JudgedPlan>, BatchError>,
}

impl GpuCheck {
    pub(crate) fn run(&self) -> Result<Outcome, GpuCheckError> {
        let tools = BatchTools::from_environment().map_err(GpuCheckError::ToolsUnavailable)?;
        let file = (tools.sources.file(Path::new(DECLARATION_PATH)))
            .map_err(GpuCheckError::DeclarationNotInSources)?;
        let declaration = Declaration::read(&file)?;
        let executor = match &self.executor {
            Some(executor) => executor.clone(),
            None => HostExecutor::Node(
                (KernelDevices::running().only_render_node())
                    .map_err(GpuCheckError::RenderNodeUnchosen)?
                    .path()
                    .to_owned(),
            ),
        };
        executor.check_openable()?;
        let driver = executor.driver(&tools.sources)?;
        let DriverBatches { batches, skipped } =
            DriverBatches::select(&tools, &declaration, &executor.source(), &driver)?;
        let working_dir = env::current_dir().map_err(GpuCheckError::WorkingDirUnknown)?;
        let check_dir = create_check_dir(&working_dir, &batches)?;
        let (mut out, mut err) = (io::stdout(), io::stderr());
        write_start(&mut out, &executor, &batches, &skipped, check_dir.path())
            .map_err(GpuCheckError::StartUnwritable)?;
        let dir = check_dir.keep();
        let run_tools = tools.into_run_tools();
        let Blocked {
            work: checked,
            interrupt,
        } = while_blocked(|interrupts| {
            check_batches(&batches, &dir, |batch, batch_dir| {
                batch.run(&run_tools, batch_dir, &dir, interrupts)
            })
        })
        .map_err(GpuCheckError::Interrupts)?;
        let outcome = outcome_of(&checked, interrupt);
        let reached = outcome.as_ref().ok().copied();
        let end = write_end(&mut out, &mut err, &checked, interrupt, reached, &dir);
        if let Err(source) = end {
            let unwritable = EndUnwritable {
                outcome: reached,
                source,
            };
            let _exit_status_still_gives_the_outcome =
                write_failure(&mut err, program_name(), &unwritable);
        }
        outcome
    }
}

fn create_check_dir(
    working_dir: &Path,
    batches: &[(&BatchName, Batch)],
) -> Result<TempDir, GpuCheckError> {
    let dir = (tempfile::Builder::new().prefix(&format!("gpu-check-{}-", utc_now_for_dir_name())))
        .tempdir_in(working_dir)
        .map_err(|source| GpuCheckError::CheckDirUncreatable {
            working_dir: working_dir.to_owned(),
            source,
        })?;
    SocketPaths::check_fit_in(dir.path()).map_err(GpuCheckError::SocketsUnplaced)?;
    for (name, batch) in batches {
        (batch.write_to_new_dir(&name.dir_in(dir.path()))).map_err(|source| {
            GpuCheckError::BatchDirUnwritable {
                batch: (*name).clone(),
                source: Box::new(source),
            }
        })?;
    }
    Ok(dir)
}

fn check_batches<'a>(
    batches: &[(&'a BatchName, Batch)],
    dir: &Path,
    mut run_batch: impl FnMut(&Batch, &Path) -> Result<Vec<PlanRun>, BatchError>,
) -> Vec<CheckedBatch<'a>> {
    let check = |(name, batch): &(&'a BatchName, Batch)| {
        let batch_dir = name.dir_in(dir);
        let runs = run_batch(batch, &batch_dir);
        CheckedBatch {
            name,
            plans: runs.map(|runs| {
                let runs = runs
                    .into_iter()
                    .map(|run| (run.plan().to_owned(), Some(run)));
                judge_runs(&batch_dir, runs)
            }),
        }
    };
    batches.iter().map(check).collect()
}

fn outcome_of(
    checked: &[CheckedBatch<'_>],
    interrupt: Option<Interrupt>,
) -> Result<Outcome, GpuCheckError> {
    let plans = || (checked.iter()).flat_map(|batch| batch.plans.iter().flatten());
    let unrun = (checked.iter())
        .filter(|batch| batch.plans.is_err())
        .count();
    let unjudged = plans().filter(|plan| plan.outcome().is_err()).count();
    let outcomes = plans().filter_map(|plan| plan.outcome().ok());
    match Outcome::of_all(outcomes).map(|outcome| command_outcome(outcome, interrupt)) {
        Some(outcome) if unrun == 0 && unjudged == 0 => Ok(outcome),
        _ => Err(GpuCheckError::Unfinished { unrun, unjudged }),
    }
}

fn write_start(
    out: &mut impl Write,
    executor: &HostExecutor,
    batches: &[(&BatchName, Batch)],
    skipped: &NotForDriver<'_>,
    dir: &Path,
) -> io::Result<()> {
    match executor {
        HostExecutor::Node(node) => {
            writeln!(out, "The GPU check opens the GPU at {}.", node.display())?;
        }
        HostExecutor::Snapshot(_) | HostExecutor::Emulated(_) => {
            writeln!(
                out,
                "The GPU check runs without a GPU, with the executor {executor}."
            )?;
        }
    }
    if !skipped.plans.is_empty() {
        writeln!(
            out,
            "It does not run these plans, which are not for the DRM driver {:?} of the GPU:",
            skipped.driver
        )?;
        for (batch, plan) in &skipped.plans {
            let plan = plan.file_name().unwrap_or(plan.as_os_str());
            writeln!(out, "    {batch}/{}", plan.display())?;
        }
    }
    let plans = || batches.iter().flat_map(|(_, batch)| &batch.plans);
    let guests: BTreeSet<_> = plans()
        .map(|plan| (plan.guest.memory.0, plan.guest.cpus))
        .collect();
    let guests: Vec<_> = (guests.iter())
        .map(|(memory, cpus)| format!("{memory} MiB of memory and {cpus} CPUs"))
        .collect();
    writeln!(
        out,
        "It boots {} small VMs one after the other, one for each plan, each with {}.",
        plans().count(),
        guests.join(", or ")
    )?;
    writeln!(
        out,
        "It needs no root and installs nothing. It writes every file into"
    )?;
    writeln!(out, "    {}", dir.display())?;
    writeln!(out, "which you can delete once you no longer need it.")
}

fn write_end(
    out: &mut impl Write,
    err: &mut impl Write,
    checked: &[CheckedBatch<'_>],
    interrupt: Option<Interrupt>,
    outcome: Option<Outcome>,
    dir: &Path,
) -> io::Result<()> {
    let out = &mut FirstFailure::of(out);
    writeln!(out)?;
    writeln!(out, "The outcome of each plan:")?;
    for CheckedBatch { name, plans } in checked {
        match plans {
            Ok(plans) => {
                for judged in plans {
                    write_plan(out, err, name, judged)?;
                }
            }
            Err(error) => write_failure(err, format!("    {name}"), error)?,
        }
    }
    if let Some(Interrupt) = interrupt {
        writeln!(out, "A person interrupted the GPU check.")?;
    }
    match outcome {
        Some(outcome) => {
            writeln!(
                out,
                "The outcome of the GPU check is {outcome}. Every file it wrote is in"
            )?;
        }
        None => writeln!(
            out,
            "The GPU check did not finish. Every file it wrote is in"
        )?,
    }
    writeln!(out, "    {}", dir.display())?;
    out.finish()
}

struct FirstFailure<W> {
    inner: W,
    failure: Option<io::Error>,
}

impl<W: Write> FirstFailure<W> {
    fn of(inner: W) -> Self {
        FirstFailure {
            inner,
            failure: None,
        }
    }

    fn finish(&mut self) -> io::Result<()> {
        self.failure.take().map_or(Ok(()), Err)
    }
}

impl<W: Write> Write for FirstFailure<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failure.is_none() {
            match self.inner.write(buf) {
                Err(error) if error.kind() != io::ErrorKind::Interrupted => {
                    self.failure = Some(error);
                }
                written => return written,
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.failure.is_none() {
            self.failure = self.inner.flush().err();
        }
        Ok(())
    }
}

fn write_plan(
    out: &mut impl Write,
    err: &mut impl Write,
    batch: &BatchName,
    judged: &JudgedPlan,
) -> io::Result<()> {
    let plan = (judged.plan.file_name()).unwrap_or(judged.plan.as_os_str());
    let plan = format!("{batch}/{}", plan.display());
    match (&judged.judgement, judged.outcome()) {
        (PlanJudgement::Judged { judgement, .. }, _) => {
            write!(out, "{}", judgement.outcome_lines("    ", plan))
        }
        (
            PlanJudgement::WithoutEvidence {
                state: PlanWithoutEvidence::NotRunAfterInterrupt,
                ..
            },
            Ok(outcome),
        ) => {
            writeln!(out, "    {outcome}: {plan}, not run after the interrupt")
        }
        (_, Ok(outcome)) => writeln!(out, "    {outcome}: {plan}"),
        (_, Err(error)) => write_failure(err, format!("    {plan}"), error),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::PathBuf;

    use ftlproxy_causes::failure_line;
    use ftlproxy_plan::Requirement;

    use super::*;
    use crate::batch::error::RunUnjudged;
    use crate::batch::fixtures::batch_of;
    use crate::console::Skipped;
    use crate::judge::{self, RunJudgement};
    use crate::qemu::MemoryMib;
    use crate::run::{CollectError, CollectFailure};
    use crate::sockets::RunSockets;

    const CHECK_DIR: &str = "/work/gpu-check-20261124T120000Z-abc123";

    fn written(
        write: impl FnOnce(&mut Vec<u8>, &mut Vec<u8>) -> io::Result<()>,
    ) -> (String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        write(&mut out, &mut err).unwrap();
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn lines_among<'a>(text: &'a str, expected: &[&str]) -> Vec<&'a str> {
        text.lines()
            .filter(|line| expected.contains(line))
            .collect()
    }

    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn unjudged() -> PlanJudgement {
        PlanJudgement::Unjudged {
            run_dir: PathBuf::from("run"),
            error: RunUnjudged::VerdictDirUncreatable {
                dir: PathBuf::from("run/verdicts"),
                source: io::Error::other("full"),
            },
        }
    }

    fn without_evidence(state: PlanWithoutEvidence) -> PlanJudgement {
        PlanJudgement::WithoutEvidence {
            run_dir: None,
            state,
        }
    }

    fn judged(plan: &str, judgement: PlanJudgement) -> JudgedPlan {
        JudgedPlan {
            plan: PathBuf::from(plan),
            judgement,
        }
    }

    fn names() -> [BatchName; 2] {
        ["base", "nixos"].map(|name| BatchName::try_from(name.to_owned()).unwrap())
    }

    fn batches<'a>(names: &'a [BatchName; 2], root: &Path) -> Vec<(&'a BatchName, Batch)> {
        (names.iter().zip(["a.toml", "b.toml"]))
            .map(|(name, plan)| (name, batch_of(root, &[PathBuf::from(plan)])))
            .collect()
    }

    fn failed(plan: &Path) -> PlanRun {
        PlanRun::Failed {
            plan: plan.to_owned(),
            dir: None,
            failure: CollectFailure::of(&CollectError::NoProbe),
        }
    }

    #[test]
    fn every_file_of_the_check_is_in_its_new_directory_and_each_batch_is_judged() {
        let (root, working) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let names = names();
        let batches = batches(&names, root.path());
        let dir = create_check_dir(working.path(), &batches).unwrap().keep();
        assert_eq!(dir.parent(), Some(working.path()));
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("gpu-check-"), "{name}");
        let passed = judge::tests::run_dir(None);
        let mut sockets = Vec::new();
        let checked = check_batches(&batches, &dir, |batch, batch_dir| {
            assert_eq!(batch_dir.parent(), Some(dir.as_path()));
            let run_sockets = RunSockets::create_in(&dir).unwrap();
            sockets.push(run_sockets.paths.device.path().to_owned());
            let plan = &batch.plans[0].path;
            Ok(vec![match sockets.len() {
                1 => failed(plan),
                _ => PlanRun::Collected {
                    plan: plan.clone(),
                    dir: passed.path().to_owned(),
                },
            }])
        });
        assert_eq!(sockets.len(), 2);
        assert!(sockets.iter().all(|socket| socket.starts_with(&dir)));
        assert!(
            sockets
                .iter()
                .all(|socket| !socket.parent().unwrap().exists())
        );
        let outcomes: Vec<_> = (checked.iter())
            .map(|batch| batch.plans.as_ref().unwrap()[0].outcome().ok())
            .collect();
        assert_eq!(outcomes, [Some(Outcome::Failed), Some(Outcome::Passed)]);
        assert_eq!(outcome_of(&checked, None).unwrap(), Outcome::Failed);
        for batch in ["base", "nixos"] {
            assert!(dir.join(batch).join("batch.json").is_file(), "{batch}");
        }
        assert!(dir.join("nixos/verdicts").is_dir());
        assert_eq!(fs::read_dir(working.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_batch_that_does_not_run_to_the_end_leaves_the_next_running_and_the_check_unfinished() {
        let (root, working) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let names = names();
        let batches = batches(&names, root.path());
        let dir = create_check_dir(working.path(), &batches).unwrap().keep();
        let mut ran = Vec::new();
        let checked = check_batches(&batches, &dir, |batch, batch_dir| {
            ran.push(batch_dir.to_owned());
            match ran.len() {
                1 => Err(BatchError::EvidenceDirUncreatable {
                    dir: batch_dir.join("evidence"),
                    source: io::Error::other("full"),
                }),
                _ => Ok(vec![failed(&batch.plans[0].path)]),
            }
        });
        assert_eq!(ran, [dir.join("base"), dir.join("nixos")]);
        assert!(matches!(
            outcome_of(&checked, None),
            Err(GpuCheckError::Unfinished {
                unrun: 1,
                unjudged: 0
            })
        ));
    }

    #[test]
    fn a_working_directory_too_deep_for_the_sockets_is_left_as_it_was() {
        let (root, working) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let deep = working.path().join("d".repeat(80));
        fs::create_dir(&deep).unwrap();
        let names = names();
        let refused = create_check_dir(&deep, &batches(&names, root.path())).err();
        assert!(
            matches!(refused, Some(GpuCheckError::SocketsUnplaced(_))),
            "{refused:?}"
        );
        assert_eq!(fs::read_dir(&deep).unwrap().count(), 0);
    }

    #[test]
    fn the_start_names_the_render_node_the_vms_and_the_directory_of_the_check() {
        let root = tempfile::tempdir().unwrap();
        let names = names();
        let batches = batches(&names, root.path());
        let node = HostExecutor::Node(PathBuf::from("/dev/dri/renderD128"));
        let (out, err) = written(|out, _| {
            write_start(out, &node, &batches, &all_for_xe(), Path::new(CHECK_DIR))
        });
        let dir_line = format!("    {CHECK_DIR}");
        let expected = [
            "The GPU check opens the GPU at /dev/dri/renderD128.",
            "It boots 2 small VMs one after the other, one for each plan, each with 2048 MiB of \
             memory and 4 CPUs.",
            &dir_line,
        ];
        assert_eq!(lines_among(&out, &expected), expected);
        assert_eq!(err, "");
    }

    fn all_for_xe() -> NotForDriver<'static> {
        NotForDriver {
            driver: "xe",
            plans: Vec::new(),
        }
    }

    #[test]
    fn the_start_lists_the_plans_that_are_not_for_the_driver_of_the_gpu() {
        let root = tempfile::tempdir().unwrap();
        let names = names();
        let batches = batches(&names, root.path());
        let node = HostExecutor::Node(PathBuf::from("/dev/dri/renderD128"));
        let skipped = NotForDriver {
            driver: "other",
            plans: vec![(&names[1], root.path().join("tests/plans/vulkan.toml"))],
        };
        let (out, _) =
            written(|out, _| write_start(out, &node, &batches, &skipped, Path::new(CHECK_DIR)));
        let expected = [
            "The GPU check opens the GPU at /dev/dri/renderD128.",
            "It does not run these plans, which are not for the DRM driver \"other\" of the GPU:",
            "    nixos/vulkan.toml",
            "It boots 2 small VMs one after the other, one for each plan, each with 2048 MiB of \
             memory and 4 CPUs.",
        ];
        assert_eq!(lines_among(&out, &expected), expected);
    }

    #[test]
    fn a_start_that_cannot_be_written_fails_with_the_failure_of_its_writer() {
        let root = tempfile::tempdir().unwrap();
        let names = names();
        let batches = batches(&names, root.path());
        let node = HostExecutor::Node(PathBuf::from("/dev/dri/renderD128"));
        let failed = write_start(
            &mut Closed,
            &node,
            &batches,
            &all_for_xe(),
            Path::new(CHECK_DIR),
        );
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn the_start_without_a_gpu_names_the_executor_and_each_size_of_vm_once() {
        let root = tempfile::tempdir().unwrap();
        let names = names();
        let mut batches = batches(&names, root.path());
        let larger = &mut batches[1].1.plans[0].guest;
        (larger.memory, larger.cpus) = (MemoryMib(4096), 2);
        let emulated = HostExecutor::Emulated(PathBuf::from("tests/snapshots/small-vram.json"));
        let dir = Path::new(CHECK_DIR);
        let (out, _) = written(|out, _| write_start(out, &emulated, &batches, &all_for_xe(), dir));
        let lines: Vec<_> = out.lines().take(2).collect();
        assert_eq!(
            lines,
            [
                "The GPU check runs without a GPU, with the executor \
                 emulated:tests/snapshots/small-vram.json.",
                "It boots 2 small VMs one after the other, one for each plan, each with 2048 MiB of \
                 memory and 4 CPUs, or 4096 MiB of memory and 2 CPUs.",
            ]
        );
    }

    #[test]
    fn the_end_of_a_finished_check_gives_each_plan_and_the_outcome() {
        let names = names();
        let skipped = Skipped {
            step: "c".into(),
            requires: vec![Requirement::Replies],
        };
        let incomplete = PlanJudgement::Judged {
            run_dir: PathBuf::from("run"),
            judgement: RunJudgement {
                outcome: Outcome::Incomplete,
                skipped: vec![skipped],
            },
        };
        let checked = [
            CheckedBatch {
                name: &names[0],
                plans: Ok(vec![judged("a.toml", incomplete)]),
            },
            CheckedBatch {
                name: &names[1],
                plans: Ok(vec![judged(
                    "tests/plans/b.toml",
                    without_evidence(PlanWithoutEvidence::NotRun),
                )]),
            },
        ];
        let dir = Path::new(CHECK_DIR);
        let failed = Some(Outcome::Failed);
        let (out, err) = written(|out, err| write_end(out, err, &checked, None, failed, dir));
        let dir_line = format!("    {CHECK_DIR}");
        let expected = [
            "    skipped \"c\", which requires replies",
            "    incomplete: base/a.toml",
            "    failed: nixos/b.toml",
            "The outcome of the GPU check is failed. Every file it wrote is in",
            &dir_line,
        ];
        assert_eq!(lines_among(&out, &expected), expected);
        assert_eq!(err, "");
    }

    #[test]
    fn the_end_of_an_interrupted_check_names_each_plan_that_did_not_run_and_is_incomplete() {
        let names = names();
        let interrupted = PlanJudgement::Judged {
            run_dir: PathBuf::from("run"),
            judgement: RunJudgement {
                outcome: Outcome::Incomplete,
                skipped: Vec::new(),
            },
        };
        let checked = [
            CheckedBatch {
                name: &names[0],
                plans: Ok(vec![
                    judged("a.toml", interrupted),
                    judged(
                        "b.toml",
                        without_evidence(PlanWithoutEvidence::NotRunAfterInterrupt),
                    ),
                ]),
            },
            CheckedBatch {
                name: &names[1],
                plans: Ok(vec![judged(
                    "c.toml",
                    without_evidence(PlanWithoutEvidence::NotRunAfterInterrupt),
                )]),
            },
        ];
        let outcome = outcome_of(&checked, Some(Interrupt)).unwrap();
        assert_eq!(outcome, Outcome::Incomplete);
        let dir = Path::new(CHECK_DIR);
        let (out, err) =
            written(|out, err| write_end(out, err, &checked, Some(Interrupt), Some(outcome), dir));
        let dir_line = format!("    {CHECK_DIR}");
        let expected = [
            "    incomplete: base/a.toml",
            "    incomplete: base/b.toml, not run after the interrupt",
            "    incomplete: nixos/c.toml, not run after the interrupt",
            "A person interrupted the GPU check.",
            "The outcome of the GPU check is incomplete. Every file it wrote is in",
            &dir_line,
        ];
        assert_eq!(lines_among(&out, &expected), expected);
        assert_eq!(err, "");
    }

    #[test]
    fn an_interrupt_after_the_last_run_leaves_the_check_incomplete_and_is_in_its_end() {
        let names = names();
        let passed = PlanJudgement::Judged {
            run_dir: PathBuf::from("run"),
            judgement: RunJudgement {
                outcome: Outcome::Passed,
                skipped: Vec::new(),
            },
        };
        let checked = [CheckedBatch {
            name: &names[0],
            plans: Ok(vec![judged("a.toml", passed)]),
        }];
        assert_eq!(outcome_of(&checked, None).unwrap(), Outcome::Passed);
        let outcome = outcome_of(&checked, Some(Interrupt)).unwrap();
        assert_eq!(outcome, Outcome::Incomplete);
        let dir = Path::new(CHECK_DIR);
        let (out, err) =
            written(|out, err| write_end(out, err, &checked, Some(Interrupt), Some(outcome), dir));
        let expected = [
            "    passed: base/a.toml",
            "A person interrupted the GPU check.",
            "The outcome of the GPU check is incomplete. Every file it wrote is in",
        ];
        assert_eq!(lines_among(&out, &expected), expected);
        assert_eq!(err, "");
    }

    #[test]
    fn a_run_that_cannot_be_judged_is_on_standard_error_in_place_of_an_outcome() {
        let names = names();
        let checked = [CheckedBatch {
            name: &names[1],
            plans: Ok(vec![
                judged("b.toml", without_evidence(PlanWithoutEvidence::NotRun)),
                judged("c.toml", unjudged()),
            ]),
        }];
        let dir = Path::new(CHECK_DIR);
        let (out, err) = written(|out, err| write_end(out, err, &checked, None, None, dir));
        assert!(!out.contains("c.toml"), "{out}");
        let PlanJudgement::Unjudged { error, .. } =
            &checked[0].plans.as_ref().unwrap()[1].judgement
        else {
            panic!("the run of c.toml cannot be judged");
        };
        assert_eq!(err, format!("    nixos/c.toml: {}\n", failure_line(error)));
    }

    #[test]
    fn an_end_whose_standard_output_fails_still_gives_every_failure_on_standard_error() {
        let names = names();
        let checked = [
            CheckedBatch {
                name: &names[0],
                plans: Err(BatchError::EvidenceDirUncreatable {
                    dir: PathBuf::from("base/evidence"),
                    source: io::Error::other("full"),
                }),
            },
            CheckedBatch {
                name: &names[1],
                plans: Ok(vec![judged("c.toml", unjudged())]),
            },
        ];
        let mut err = Vec::new();
        let ended = write_end(
            &mut Closed,
            &mut err,
            &checked,
            None,
            None,
            Path::new(CHECK_DIR),
        );
        assert_eq!(ended.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        let subjects: Vec<_> = (String::from_utf8(err).unwrap().lines())
            .map(|line| line.split_once(": ").unwrap().0.to_owned())
            .collect();
        assert_eq!(subjects, ["    base", "    nixos/c.toml"]);
    }

    #[test]
    fn the_end_of_an_unfinished_check_gives_why_a_batch_did_not_run_on_standard_error() {
        let names = names();
        let checked = [
            CheckedBatch {
                name: &names[0],
                plans: Err(BatchError::EvidenceDirUncreatable {
                    dir: PathBuf::from("base/evidence"),
                    source: io::Error::other("full"),
                }),
            },
            CheckedBatch {
                name: &names[1],
                plans: Ok(vec![judged(
                    "b.toml",
                    without_evidence(PlanWithoutEvidence::NotRun),
                )]),
            },
        ];
        let dir = Path::new(CHECK_DIR);
        let (out, err) = written(|out, err| write_end(out, err, &checked, None, None, dir));
        let dir_line = format!("    {CHECK_DIR}");
        let expected = [
            "    failed: nixos/b.toml",
            "The GPU check did not finish. Every file it wrote is in",
            &dir_line,
        ];
        assert_eq!(lines_among(&out, &expected), expected);
        let Err(unrun) = &checked[0].plans else {
            panic!("the first batch did not run to the end");
        };
        assert_eq!(err, format!("    base: {}\n", failure_line(unrun)));
    }
}
