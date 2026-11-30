// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_report::{NextStep, Outcome};
use serde::Serialize;

use crate::error::MemtestError;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StepKind {
    Open,
    VmCreate,
    GemCreate,
    MmapOffset,
    MapPrivate,
    Map,
    WritePattern,
    ReadBack,
    Bind,
    Unbind,
    Unmap,
    GemClose,
    VmDestroy,
    Rebind,
    WriteBatch,
    QueueCreate,
    SyncobjCreate,
    Exec,
    SyncobjWait,
    QueueBan,
    Clear,
    WaitUserFence,
    SyncobjDestroy,
    QueueDestroy,
    Export,
    ExportRefused,
    Import,
    Importer,
    MapBuffer,
    FileClose,
    KernelLog,
}

const KERNEL_LOG: &str = "check the kernel log for an error of xe or of the module, and the relay \
                          log for the call that failed";
const COPY: &str = "check the kernel log and the relay log for a copy of the object between the \
                    guest and the host that failed";
const GPU_RESET: &str = "check the kernel log for a hang or a reset of the GPU";

impl NextStep for StepKind {
    fn next_step(&self) -> &'static str {
        match self {
            StepKind::Open => "pass the render node of an xe device that the program may open",
            StepKind::GemCreate => {
                "check that the device has VRAM that the CPU can map, and the kernel log for an \
                 error of xe"
            }
            StepKind::Bind => {
                "pass --pat-index for a device that the quirk table of xe does not know, and check \
                 the kernel log for an error of xe"
            }
            StepKind::MapPrivate => {
                "check that the module refuses a private writable mapping of an object with EINVAL"
            }
            StepKind::ExportRefused => {
                "check that the module refuses to export an object private to a VM with EPERM"
            }
            StepKind::Importer => {
                "read the report of the importing process, which it wrote to standard error"
            }
            StepKind::KernelLog => {
                "read the warnings of the kernel in the error, and the relay log for the call \
                 that caused them"
            }
            StepKind::Rebind => {
                "check that --rebind names the PCI address of the transport device of the module, \
                 and that the program may write the unbind and bind files of its driver"
            }
            StepKind::VmCreate
            | StepKind::MmapOffset
            | StepKind::Map
            | StepKind::Unbind
            | StepKind::Unmap
            | StepKind::GemClose
            | StepKind::VmDestroy
            | StepKind::QueueCreate
            | StepKind::SyncobjCreate
            | StepKind::Exec
            | StepKind::SyncobjDestroy
            | StepKind::QueueDestroy
            | StepKind::Export
            | StepKind::Import
            | StepKind::MapBuffer
            | StepKind::FileClose => KERNEL_LOG,
            StepKind::WritePattern
            | StepKind::ReadBack
            | StepKind::WriteBatch
            | StepKind::Clear => COPY,
            StepKind::SyncobjWait | StepKind::QueueBan | StepKind::WaitUserFence => GPU_RESET,
        }
    }
}

pub(crate) type Failed = ftlproxy_report::Failed<StepKind, i32>;

pub(crate) fn failed(step: StepKind) -> impl Fn(MemtestError) -> Failed {
    move |error| Failed::of_error(step, error.errno(), &error)
}

#[derive(Serialize)]
pub(crate) struct Step {
    step: StepKind,
    #[serde(flatten)]
    got: Got,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Got {
    Nothing,
    Vm { vm: u32 },
    Object { handle: u32, size: u64 },
    MmapOffset { offset: u64 },
    Bytes { offset: usize, len: usize },
    Binding { addr: u64, range: u64 },
    Queue { queue: u32, engine_class: u16 },
    Syncobj { syncobj: u32 },
    Stored { system: u32, vram: u32 },
}

impl Step {
    pub(crate) fn new(step: StepKind, got: Got) -> Step {
        Step { step, got }
    }
}

#[derive(Serialize)]
pub(crate) struct Report {
    pub(crate) steps: Vec<Step>,
    pub(crate) failed: Option<Failed>,
}

impl Outcome for Report {
    fn passed(&self) -> bool {
        self.failed.is_none()
    }
}

#[cfg(test)]
mod tests;
