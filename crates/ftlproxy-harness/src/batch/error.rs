// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::PathBuf;

use ftlproxy_exec::Source;
use ftlproxy_report::NextStep;

use crate::booted::NoGuestToBoot;
use crate::evidence::EvidenceFileError;
use crate::guests::{EnvironmentPathUnset, GuestsUnavailable};
use crate::interrupts::InterruptsError;
use crate::judge::JudgeError;
use crate::sockets::RunSocketsError;

#[derive(Debug)]
pub(crate) enum BatchError {
    RemoteExecutor(Source),
    SettingsUnreadable {
        file: PathBuf,
        source: io::Error,
    },
    SettingsInvalid {
        file: PathBuf,
        source: toml::de::Error,
    },
    SettingsOfNoPlan {
        file: PathBuf,
        name: String,
    },
    GuestUnbootable {
        plan: PathBuf,
        source: NoGuestToBoot,
    },
    PlanUnnamed(PathBuf),
    PlanNameTaken {
        name: OsString,
    },
    PlanUnreadable {
        plan: PathBuf,
        source: io::Error,
    },
    PlanInvalid {
        plan: PathBuf,
        source: toml::de::Error,
    },
    OutsideRepository(PathBuf),
    BatchDirTaken(PathBuf),
    BatchDirUncreatable {
        dir: PathBuf,
        source: io::Error,
    },
    PathUnset(EnvironmentPathUnset),
    Guests(GuestsUnavailable),
    BatchFileUnwritable(EvidenceFileError),
    SocketsUnplaced(RunSocketsError),
    Interrupts(InterruptsError),
    BatchDirUnresolvable {
        dir: PathBuf,
        source: io::Error,
    },
    EvidenceDirUncreatable {
        dir: PathBuf,
        source: io::Error,
    },
    RunDirOutsideBatch(PathBuf),
    RanUnwritable(EvidenceFileError),
    RunsUncollected {
        failed: usize,
        runs: usize,
    },
}

impl fmt::Display for BatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BatchError::RemoteExecutor(executor) => write!(
                f,
                "a batch on the host runs no remote executor, such as {executor}"
            ),
            BatchError::SettingsUnreadable { file, .. }
            | BatchError::SettingsInvalid { file, .. } => write!(f, "{}", file.display()),
            BatchError::SettingsOfNoPlan { file, name } => write!(
                f,
                "{} changes the settings of {name:?}, which is not the file name of any plan of \
                 the batch",
                file.display()
            ),
            BatchError::GuestUnbootable { plan, .. } => {
                write!(f, "the guest of the plan {}", plan.display())
            }
            BatchError::PlanUnnamed(plan) => {
                write!(f, "the plan {} has no file name", plan.display())
            }
            BatchError::PlanNameTaken { name } => {
                write!(f, "two plans have the file name {}", name.display())
            }
            BatchError::PlanUnreadable { plan, .. } | BatchError::PlanInvalid { plan, .. } => {
                write!(f, "{}", plan.display())
            }
            BatchError::OutsideRepository(path) => write!(
                f,
                "{} is not a relative path inside the repository, such as \
                 tests/plans/exec.toml, which each plan and snapshot of a batch on the host is",
                path.display()
            ),
            BatchError::BatchDirTaken(dir) => write!(
                f,
                "{} exists already, and a batch runs once in a new batch directory",
                dir.display()
            ),
            BatchError::BatchDirUncreatable { dir, .. }
            | BatchError::BatchDirUnresolvable { dir, .. }
            | BatchError::EvidenceDirUncreatable { dir, .. } => write!(f, "{}", dir.display()),
            BatchError::PathUnset(_) => {
                f.write_str("cannot find a file that a batch on the host needs")
            }
            BatchError::Guests(_) => f.write_str("cannot load the guests that the batch boots"),
            BatchError::BatchFileUnwritable(_) => f.write_str("cannot write the batch file"),
            BatchError::SocketsUnplaced(_) => f.write_str("cannot place the sockets of the runs"),
            BatchError::Interrupts(error) => error.fmt(f),
            BatchError::RanUnwritable(_) => f.write_str("cannot write ran.json"),
            BatchError::RunDirOutsideBatch(dir) => {
                write!(f, "{} is outside the batch directory", dir.display())
            }
            BatchError::RunsUncollected { failed, runs } => write!(
                f,
                "{failed} of {runs} runs failed before they collected their evidence"
            ),
        }
    }
}

impl Error for BatchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            BatchError::SettingsUnreadable { source, .. }
            | BatchError::PlanUnreadable { source, .. }
            | BatchError::BatchDirUncreatable { source, .. }
            | BatchError::BatchDirUnresolvable { source, .. }
            | BatchError::EvidenceDirUncreatable { source, .. } => Some(source),
            BatchError::Interrupts(error) => error.source(),
            BatchError::SettingsInvalid { source, .. } | BatchError::PlanInvalid { source, .. } => {
                Some(source)
            }
            BatchError::GuestUnbootable { source, .. } => Some(source),
            BatchError::PathUnset(error) => Some(error),
            BatchError::Guests(error) => Some(error),
            BatchError::SocketsUnplaced(error) => Some(error),
            BatchError::BatchFileUnwritable(error) | BatchError::RanUnwritable(error) => {
                Some(error)
            }
            _ => None,
        }
    }
}

impl NextStep for BatchError {
    fn next_step(&self) -> &'static str {
        match self {
            BatchError::RemoteExecutor(_) => {
                "run the batch with --executor node:<render node>, snapshot:<file> or emulated:<file>"
            }
            BatchError::SettingsUnreadable { .. } => {
                "check that the file of --plan-settings exists and that the harness may read it"
            }
            BatchError::SettingsInvalid { .. } => {
                "fix the file of --plan-settings at the line that the error names"
            }
            BatchError::SettingsOfNoPlan { .. } => {
                "name each table of the file of --plan-settings by the file name of a plan of the batch"
            }
            BatchError::GuestUnbootable { source, .. } => source.next_step(),
            BatchError::PlanUnnamed(_) => {
                "pass each plan by the path of its file, such as tests/plans/exec.toml"
            }
            BatchError::PlanNameTaken { .. } => {
                "give each plan of the batch a file name of its own"
            }
            BatchError::PlanUnreadable { .. } => {
                "check that the plan is in the batch sources of FTLPROXY_BATCH_SOURCES at its path in the repository"
            }
            BatchError::PlanInvalid { .. } => {
                "fix the plan at the line that the error names, or pass each parameter it has with --param or in the file of --plan-settings"
            }
            BatchError::OutsideRepository(_) => {
                "pass the path relative to the root of the repository, such as tests/plans/exec.toml"
            }
            BatchError::BatchDirTaken(_) => "pass a --batch-dir that does not exist yet",
            BatchError::BatchDirUncreatable { .. }
            | BatchError::BatchDirUnresolvable { .. }
            | BatchError::EvidenceDirUncreatable { .. } => {
                "check that the directory above --batch-dir exists and is writable"
            }
            BatchError::PathUnset(error) => error.next_step(),
            BatchError::Guests(error) => error.next_step(),
            BatchError::SocketsUnplaced(error) => error.next_step(),
            BatchError::BatchFileUnwritable(error) | BatchError::RanUnwritable(error) => {
                error.next_step()
            }
            BatchError::Interrupts(error) => error.next_step(),
            BatchError::RunDirOutsideBatch(_) => {
                "this is a defect of the harness, which creates each run directory of a batch in the batch directory; keep the batch directory, and until it is fixed, run each plan alone with ftlproxy-harness run"
            }
            BatchError::RunsUncollected { .. } => {
                "read the line of each plan that failed, above this line, for what to check first"
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum CheckError {
    RunsUnreadable(EvidenceFileError),
    RunsUnjudged { unjudged: usize, runs: usize },
    NoPlans,
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckError::RunsUnreadable(_) => f.write_str("cannot read the runs of the batch"),
            CheckError::RunsUnjudged { unjudged, runs } => {
                write!(f, "{unjudged} of {runs} runs cannot be judged")
            }
            CheckError::NoPlans => f.write_str("the batch has no plans"),
        }
    }
}

impl Error for CheckError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            CheckError::RunsUnreadable(error) => Some(error),
            CheckError::RunsUnjudged { .. } | CheckError::NoPlans => None,
        }
    }
}

impl NextStep for CheckError {
    fn next_step(&self) -> &'static str {
        match self {
            CheckError::RunsUnreadable(error) => error.next_step(),
            CheckError::RunsUnjudged { .. } => {
                "read the line of each run that cannot be judged, above this line, for what to check first"
            }
            CheckError::NoPlans => {
                "check that run-plans wrote the batch directory, whose batch file lists the plans of the batch"
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum RunUnjudged {
    RunDirUnnamed(RunDirUnnamed),
    VerdictDirUncreatable { dir: PathBuf, source: io::Error },
    Judge(JudgeError),
}

impl fmt::Display for RunUnjudged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunUnjudged::RunDirUnnamed(_) => {
                f.write_str("cannot name the verdict directory of the run")
            }
            RunUnjudged::VerdictDirUncreatable { dir, .. } => write!(f, "{}", dir.display()),
            RunUnjudged::Judge(_) => f.write_str("cannot judge the run"),
        }
    }
}

impl Error for RunUnjudged {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            RunUnjudged::RunDirUnnamed(error) => Some(error),
            RunUnjudged::VerdictDirUncreatable { source, .. } => Some(source),
            RunUnjudged::Judge(error) => Some(error),
        }
    }
}

impl NextStep for RunUnjudged {
    fn next_step(&self) -> &'static str {
        match self {
            RunUnjudged::RunDirUnnamed(error) => error.next_step(),
            RunUnjudged::VerdictDirUncreatable { .. } => {
                "check that the batch directory is writable and has space left"
            }
            RunUnjudged::Judge(error) => error.next_step(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct RunDirUnnamed(pub PathBuf);

impl fmt::Display for RunDirUnnamed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the run directory {} has no name", self.0.display())
    }
}

impl Error for RunDirUnnamed {}

impl NextStep for RunDirUnnamed {
    fn next_step(&self) -> &'static str {
        "check that ran.json of the batch names each run directory by a path that ends in its name"
    }
}
