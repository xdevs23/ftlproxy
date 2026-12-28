// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_exec_local::LocalOpenError;
use ftlproxy_executor::MemoryError;
use ftlproxy_report::NextStep;

use super::{IoctlFailure, SelfTestFailed, StepFailure};

const KERNEL_LOG: &str = "check the kernel log for an error of xe";
const GPU_RESET: &str = "check the kernel log for a hang or a reset of the GPU";
const LOG_LINE: &str = "read the log that the line of the log names, for the request that the \
                        session did not run or answered wrongly";
const MEMORY_LIMITS: &str = "check the memory and address space limits of the process";

impl NextStep for SelfTestFailed {
    fn next_step(&self) -> &'static str {
        match self {
            SelfTestFailed::SignalHandlerInstallFailed(_) => {
                "check that the process may install a handler for SIGUSR1"
            }
            SelfTestFailed::LogUncreated { .. } => "pass a writable --log-dir",
            SelfTestFailed::StepFailed { source, .. } => source.next_step(),
            SelfTestFailed::LogIncomplete(incomplete) => incomplete.next_step(),
        }
    }
}

impl StepFailure {
    fn next_step(&self) -> &'static str {
        match self {
            StepFailure::ExecutorUnopened { source, .. } => match source {
                LocalOpenError::DriverUnserved(_) => "pass the render node of an xe device",
                LocalOpenError::NodeUnopened(_)
                | LocalOpenError::VersionUnread(_)
                | LocalOpenError::DriverRejected(_)
                | LocalOpenError::GpuUnread(_) => source.next_step(),
            },
            StepFailure::IdentityUnread(_) => {
                "check that sysfs shows the PCI function of the render node, and the kernel log \
                 for an error of xe"
            }
            StepFailure::Ioctl { source, .. } => source.next_step(),
            StepFailure::MemoryBindRefused(MemoryError::Bind(source)) => source.next_step(),
            StepFailure::MemoryUnbindRefused(MemoryError::Unbind(source)) => source.next_step(),
            StepFailure::SessionUnopened(_)
            | StepFailure::WatchFailed(_)
            | StepFailure::EventsEnded(_)
            | StepFailure::SessionLost(_) => KERNEL_LOG,
            StepFailure::BindQueueRefused(_)
            | StepFailure::WatchRefused(_)
            | StepFailure::WriteRefused(_)
            | StepFailure::ReadRefused(_)
            | StepFailure::ReadChangedRefused(_)
            | StepFailure::MemoryBindRefused(_)
            | StepFailure::MemoryUnbindRefused(_)
            | StepFailure::ObjectFileUnread(_)
            | StepFailure::QueryReplyEmpty { .. }
            | StepFailure::EnginesMalformed
            | StepFailure::MemRegionsMalformed
            | StepFailure::SystemMemoryMissing
            | StepFailure::PlacementBeyondMask { .. }
            | StepFailure::ObjectIdZero
            | StepFailure::QueueIdZero
            | StepFailure::VmIdZero
            | StepFailure::ExecWithoutPoint
            | StepFailure::WatchUnexpected(_)
            | StepFailure::ChangesMalformed(_) => LOG_LINE,
            StepFailure::OutOfMemory(_) => "free memory on the host and run again",
            StepFailure::EngineMissing(_) => "pass an --engine that the device has",
            StepFailure::PatIndexUnknown(_) => "pass the --pat-index to bind the objects with",
            StepFailure::QueueBanned(_)
            | StepFailure::ValueMismatch { .. }
            | StepFailure::StoredReadLengthWrong { .. }
            | StepFailure::ChangeMissing { .. }
            | StepFailure::ReadBackDiffers
            | StepFailure::ChangeUnexpected { .. } => GPU_RESET,
            StepFailure::LogUnread(_) => "check that the log in --log-dir can be read",
            StepFailure::CopyEngineOff { .. } => {
                "check the kernel log for the error of xe that turned the copy engine off"
            }
            StepFailure::MemfdUncreated(_)
            | StepFailure::MemfdLengthOutOfRange(_)
            | StepFailure::MemfdUnsized(_)
            | StepFailure::MemfdMapFailed(_)
            | StepFailure::MemfdUnread(_)
            | StepFailure::MappingLengthOutOfRange(_)
            | StepFailure::ObjectMapFailed(_)
            | StepFailure::MappingUnread(_) => MEMORY_LIMITS,
        }
    }
}

impl IoctlFailure {
    fn next_step(&self) -> &'static str {
        match self {
            IoctlFailure::SegmentLengthOutOfRange(_) => {
                "report the segment of more than 4 GiB as a defect of the self-test"
            }
            IoctlFailure::SegmentsUnallocated => "free memory on the host and run again",
            IoctlFailure::Failed(_) => KERNEL_LOG,
            IoctlFailure::Refused(_)
            | IoctlFailure::SegmentsMalformed(_)
            | IoctlFailure::StructSizeWrong { .. } => LOG_LINE,
        }
    }
}
