// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::PathBuf;
use std::{fmt, io};

use ftlproxy_exec::{DEVICE_UNANSWERED_NEXT_STEP, OpenError};
use ftlproxy_render_nodes::RenderNodeUnchosen;
use ftlproxy_report::NextStep;

use super::declaration::BatchName;
use super::executor::HostExecutor;
use super::render_node_next_step::next_step_to_choose;
use crate::batch::error::BatchError;
use crate::console::Outcome;
use crate::interrupts::InterruptsError;
use crate::sockets::{SocketPathUnfit, UnfitReason};

#[derive(Debug)]
pub(crate) enum GpuCheckError {
    ToolsUnavailable(BatchError),
    DeclarationNotInSources(BatchError),
    DeclarationUnreadable {
        file: PathBuf,
        source: io::Error,
    },
    DeclarationInvalid {
        file: PathBuf,
        source: toml::de::Error,
    },
    RenderNodeUnchosen(RenderNodeUnchosen),
    NodeUnopenable {
        node: PathBuf,
        source: io::Error,
    },
    SnapshotNotInSources(BatchError),
    ExecutorUnopenable {
        executor: HostExecutor,
        source: OpenError,
    },
    IdentityUnread {
        executor: HostExecutor,
        source: io::Error,
    },
    NoPlanForDriver {
        driver: String,
    },
    BatchInvalid {
        batch: BatchName,
        source: Box<BatchError>,
    },
    WorkingDirUnknown(io::Error),
    CheckDirUncreatable {
        working_dir: PathBuf,
        source: io::Error,
    },
    SocketsUnplaced(SocketPathUnfit),
    BatchDirUnwritable {
        batch: BatchName,
        source: Box<BatchError>,
    },
    StartUnwritable(io::Error),
    Interrupts(InterruptsError),
    Unfinished {
        unrun: usize,
        unjudged: usize,
    },
}

impl fmt::Display for GpuCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GpuCheckError::ToolsUnavailable(_) => {
                f.write_str("cannot find what the GPU check runs with")
            }
            GpuCheckError::DeclarationNotInSources(_) => {
                f.write_str("cannot find the declaration of the GPU check in the batch sources")
            }
            GpuCheckError::DeclarationUnreadable { file, .. } => write!(
                f,
                "cannot read the declaration of the GPU check {}",
                file.display()
            ),
            GpuCheckError::DeclarationInvalid { file, .. } => write!(
                f,
                "{} is not a valid declaration of the GPU check",
                file.display()
            ),
            GpuCheckError::RenderNodeUnchosen(_) => {
                f.write_str("cannot choose the GPU that the check runs on")
            }
            GpuCheckError::NodeUnopenable { node, .. } => write!(
                f,
                "cannot open the render node {} for reading and writing",
                node.display()
            ),
            GpuCheckError::SnapshotNotInSources(_) => {
                f.write_str("cannot find the snapshot of the executor in the batch sources")
            }
            GpuCheckError::ExecutorUnopenable { executor, .. } => {
                write!(f, "cannot open the executor {executor}")
            }
            GpuCheckError::IdentityUnread { executor, .. } => {
                write!(f, "cannot read the identity of the device of {executor}")
            }
            GpuCheckError::NoPlanForDriver { driver } => write!(
                f,
                "no plan of the GPU check runs on the DRM driver {driver:?} of the GPU"
            ),
            GpuCheckError::BatchInvalid { batch, .. } => {
                write!(f, "the batch {batch} of the GPU check cannot run")
            }
            GpuCheckError::WorkingDirUnknown(_) => {
                f.write_str("cannot find the working directory, which receives the GPU check")
            }
            GpuCheckError::CheckDirUncreatable { working_dir, .. } => write!(
                f,
                "cannot create the directory of the GPU check in {}",
                working_dir.display()
            ),
            GpuCheckError::SocketsUnplaced(_) => {
                f.write_str("cannot place the sockets of the runs in the directory of the check")
            }
            GpuCheckError::BatchDirUnwritable { batch, .. } => {
                write!(f, "cannot write the batch directory of the batch {batch}")
            }
            GpuCheckError::StartUnwritable(_) => f.write_str(
                "the GPU check stopped before it booted a VM, since it cannot write what it is \
                 about to do to standard output",
            ),
            GpuCheckError::Interrupts(error) => error.fmt(f),
            GpuCheckError::Unfinished { unrun, unjudged } => write!(
                f,
                "{unrun} batches did not run to the end and {unjudged} runs cannot be judged"
            ),
        }
    }
}

impl Error for GpuCheckError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            GpuCheckError::ToolsUnavailable(error)
            | GpuCheckError::DeclarationNotInSources(error)
            | GpuCheckError::SnapshotNotInSources(error) => Some(error),
            GpuCheckError::BatchInvalid { source, .. }
            | GpuCheckError::BatchDirUnwritable { source, .. } => Some(&**source),
            GpuCheckError::ExecutorUnopenable { source, .. } => Some(source),
            GpuCheckError::DeclarationUnreadable { source, .. }
            | GpuCheckError::IdentityUnread { source, .. }
            | GpuCheckError::NodeUnopenable { source, .. }
            | GpuCheckError::CheckDirUncreatable { source, .. }
            | GpuCheckError::WorkingDirUnknown(source)
            | GpuCheckError::StartUnwritable(source) => Some(source),
            GpuCheckError::Interrupts(error) => error.source(),
            GpuCheckError::DeclarationInvalid { source, .. } => Some(source),
            GpuCheckError::RenderNodeUnchosen(error) => Some(error),
            GpuCheckError::SocketsUnplaced(error) => Some(error),
            GpuCheckError::NoPlanForDriver { .. } | GpuCheckError::Unfinished { .. } => None,
        }
    }
}

impl NextStep for GpuCheckError {
    fn next_step(&self) -> &'static str {
        match self {
            GpuCheckError::ToolsUnavailable(error)
            | GpuCheckError::DeclarationNotInSources(error)
            | GpuCheckError::SnapshotNotInSources(error) => error.next_step(),
            GpuCheckError::BatchInvalid { source, .. }
            | GpuCheckError::BatchDirUnwritable { source, .. } => source.next_step(),
            GpuCheckError::DeclarationUnreadable { .. } => {
                "check that the declaration is in the batch sources of FTLPROXY_BATCH_SOURCES at its path in the repository"
            }
            GpuCheckError::DeclarationInvalid { .. } => {
                "fix the declaration at the line that the error names"
            }
            GpuCheckError::RenderNodeUnchosen(error) => next_step_to_choose(error),
            GpuCheckError::NodeUnopenable { .. } => {
                "check that the user of the check is in the group that owns the render node, which ls -l shows, or select another one with --executor node:<render node>"
            }
            GpuCheckError::ExecutorUnopenable { source, .. } => source.next_step(),
            GpuCheckError::IdentityUnread { .. } => DEVICE_UNANSWERED_NEXT_STEP,
            GpuCheckError::NoPlanForDriver { .. } => {
                "run the check on a GPU of a DRM driver that the plans of tests/gpu-check.toml list, or add plans for this driver to it"
            }
            GpuCheckError::WorkingDirUnknown(_) => {
                "start the check in a directory that exists and that the user of the check may read"
            }
            GpuCheckError::CheckDirUncreatable { .. } => "start the check in a writable directory",
            GpuCheckError::SocketsUnplaced(unfit) => match unfit.reason() {
                UnfitReason::TooLong => "start the check in a directory with a shorter path",
                UnfitReason::Characters => {
                    "start the check in a directory whose path is UTF-8 without quotes or control characters"
                }
            },
            GpuCheckError::StartUnwritable(_) => {
                "run the check again with its standard output open, for example in a terminal"
            }
            GpuCheckError::Interrupts(error) => error.next_step(),
            GpuCheckError::Unfinished { .. } => {
                "read the line of each batch and run that did not finish, above this line, for what to check first"
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct EndUnwritable {
    pub(crate) outcome: Option<Outcome>,
    pub(crate) source: io::Error,
}

impl fmt::Display for EndUnwritable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.outcome {
            Some(outcome) => write!(
                f,
                "the GPU check finished with the outcome {outcome}, but cannot write the outcome \
                 of each plan"
            ),
            None => f.write_str(
                "the GPU check did not finish, and cannot write the outcome of each plan",
            ),
        }
    }
}

impl Error for EndUnwritable {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

impl NextStep for EndUnwritable {
    fn next_step(&self) -> &'static str {
        "read the outcome of the check from its exit status, and its files in the directory that its first lines show"
    }
}
