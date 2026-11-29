// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::PathBuf;
use std::{fmt, io};

use ftlproxy_report::NextStep;

use crate::batch::RunDirUnnamed;
use crate::evidence::EvidenceFileError;

#[derive(Debug)]
pub(crate) enum ReportError {
    OutputUnresolvable {
        output: PathBuf,
        source: io::Error,
    },
    OutputUndirected(PathBuf),
    ReportDirUnresolvable {
        dir: PathBuf,
        source: io::Error,
    },
    BatchDirUnresolvable {
        batch: PathBuf,
        source: io::Error,
    },
    BatchDirUnnamed(PathBuf),
    RunsUnreadable {
        batch: PathBuf,
        source: EvidenceFileError,
    },
    RunDirUnnamed(RunDirUnnamed),
    PlanUnnamed(PathBuf),
    Unwritable {
        output: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReportError::OutputUnresolvable { output: path, .. }
            | ReportError::ReportDirUnresolvable { dir: path, .. }
            | ReportError::BatchDirUnresolvable { batch: path, .. }
            | ReportError::RunsUnreadable { batch: path, .. }
            | ReportError::Unwritable { output: path, .. } => write!(f, "{}", path.display()),
            ReportError::OutputUndirected(output) => {
                write!(f, "the report {} has no directory", output.display())
            }
            ReportError::BatchDirUnnamed(batch) => {
                write!(f, "the batch directory {} has no name", batch.display())
            }
            ReportError::RunDirUnnamed(_) => {
                f.write_str("cannot name the verdict directory of a run")
            }
            ReportError::PlanUnnamed(plan) => {
                write!(f, "the plan {} has no file name", plan.display())
            }
        }
    }
}

impl Error for ReportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ReportError::OutputUnresolvable { source, .. }
            | ReportError::ReportDirUnresolvable { source, .. }
            | ReportError::BatchDirUnresolvable { source, .. }
            | ReportError::Unwritable { source, .. } => Some(source),
            ReportError::RunsUnreadable { source, .. } => Some(source),
            ReportError::RunDirUnnamed(error) => Some(error),
            ReportError::OutputUndirected(_)
            | ReportError::BatchDirUnnamed(_)
            | ReportError::PlanUnnamed(_) => None,
        }
    }
}

impl NextStep for ReportError {
    fn next_step(&self) -> &'static str {
        match self {
            ReportError::OutputUnresolvable { .. } => {
                "pass an --output that names a file, from a current directory that still exists"
            }
            ReportError::OutputUndirected(_) => "pass an --output that names a file in a directory",
            ReportError::ReportDirUnresolvable { .. } => {
                "check that the directory of --output exists"
            }
            ReportError::BatchDirUnresolvable { .. } => "check that each batch directory exists",
            ReportError::BatchDirUnnamed(_) => {
                "pass each batch directory by a path that ends in its name"
            }
            ReportError::RunsUnreadable { source, .. } => source.next_step(),
            ReportError::RunDirUnnamed(error) => error.next_step(),
            ReportError::PlanUnnamed(_) => {
                "check that the batch file of the batch names each plan by the path of its file"
            }
            ReportError::Unwritable { .. } => {
                "check that the directory of --output is writable and has space left"
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum JudgedRunUnreadable {
    RunDirUnnamed(RunDirUnnamed),
    InputsUnreadable(EvidenceFileError),
    VerdictUnreadable(EvidenceFileError),
}

impl fmt::Display for JudgedRunUnreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JudgedRunUnreadable::RunDirUnnamed(_) => {
                f.write_str("cannot name the verdict directory of the run")
            }
            JudgedRunUnreadable::InputsUnreadable(_) => {
                f.write_str("cannot read the inputs of the run")
            }
            JudgedRunUnreadable::VerdictUnreadable(_) => {
                f.write_str("cannot read the verdict on the run")
            }
        }
    }
}

impl Error for JudgedRunUnreadable {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            JudgedRunUnreadable::RunDirUnnamed(error) => Some(error),
            JudgedRunUnreadable::InputsUnreadable(error)
            | JudgedRunUnreadable::VerdictUnreadable(error) => Some(error),
        }
    }
}
