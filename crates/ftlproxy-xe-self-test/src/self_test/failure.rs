// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::num::TryFromIntError;
use std::path::PathBuf;
use std::sync::mpsc::RecvError;

use ftlproxy_exec_local::LocalOpenError;
use ftlproxy_executor::{CallError, MemoryError, ObjectFileError};
use ftlproxy_host_driver::unknown_device::UnknownDevice;
use ftlproxy_log::{LogIncomplete, ReadError};
use ftlproxy_wire::WireError;
use ftlproxy_wire::session::{QueueId, WatchId};
use vm_memory::VolatileMemoryError;
use vm_memory::mmap::MmapRegionError;

use super::{Engine, Step};

mod next_step;

#[derive(Debug)]
pub(crate) enum SelfTestFailed {
    SignalHandlerInstallFailed(io::Error),
    LogUncreated { dir: PathBuf, source: io::Error },
    StepFailed { step: Step, source: StepFailure },
    LogIncomplete(LogIncomplete),
}

impl fmt::Display for SelfTestFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SelfTestFailed::SignalHandlerInstallFailed(_) => {
                f.write_str("cannot install the handler of SIGUSR1")
            }
            SelfTestFailed::LogUncreated { dir, .. } => {
                write!(f, "cannot create a log in {}", dir.display())
            }
            SelfTestFailed::StepFailed { step, .. } => write!(f, "step {step} failed"),
            SelfTestFailed::LogIncomplete(incomplete) => incomplete.fmt(f),
        }
    }
}

impl Error for SelfTestFailed {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            SelfTestFailed::SignalHandlerInstallFailed(source)
            | SelfTestFailed::LogUncreated { source, .. } => Some(source),
            SelfTestFailed::StepFailed { source, .. } => Some(source),
            SelfTestFailed::LogIncomplete(incomplete) => incomplete.source(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ReadBackPlace {
    Object,
    Memfd,
    Mapping,
}

impl fmt::Display for ReadBackPlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ReadBackPlace::Object => "the object",
            ReadBackPlace::Memfd => "the memfd",
            ReadBackPlace::Mapping => "the mapping",
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum WireBuffer {
    Change,
    Batch,
    Range,
}

impl fmt::Display for WireBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WireBuffer::Change => "the change",
            WireBuffer::Batch => "the batch",
            WireBuffer::Range => "the range",
        })
    }
}

#[derive(Debug)]
pub(crate) enum IoctlFailure {
    SegmentLengthOutOfRange(TryFromIntError),
    SegmentsUnallocated,
    Refused(CallError),
    Failed(io::Error),
    SegmentsMalformed(WireError),
    StructSizeWrong { expected: usize, got: usize },
}

impl fmt::Display for IoctlFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IoctlFailure::SegmentLengthOutOfRange(_) => {
                f.write_str("the length of a segment does not fit 32 bits")
            }
            IoctlFailure::SegmentsUnallocated => f.write_str("no memory for the segments"),
            IoctlFailure::Refused(_) => f.write_str("the session did not run it"),
            IoctlFailure::Failed(_) => f.write_str("the driver returned an error"),
            IoctlFailure::SegmentsMalformed(_) => {
                f.write_str("the returned segments are malformed")
            }
            IoctlFailure::StructSizeWrong { expected, got } => write!(
                f,
                "the returned struct has {got} bytes, not the {expected} of its type"
            ),
        }
    }
}

impl Error for IoctlFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            IoctlFailure::SegmentLengthOutOfRange(source) => Some(source),
            IoctlFailure::Refused(source) => Some(source),
            IoctlFailure::Failed(source) => Some(source),
            IoctlFailure::SegmentsMalformed(source) => Some(source),
            IoctlFailure::SegmentsUnallocated | IoctlFailure::StructSizeWrong { .. } => None,
        }
    }
}

#[derive(Debug)]
pub(crate) enum StepFailure {
    ExecutorUnopened {
        render: PathBuf,
        source: LocalOpenError,
    },
    IdentityUnread(io::Error),
    SessionUnopened(io::Error),
    Ioctl {
        cmd: u32,
        source: IoctlFailure,
    },
    BindQueueRefused(CallError),
    WatchRefused(CallError),
    WriteRefused(CallError),
    ReadRefused(CallError),
    ReadChangedRefused(CallError),
    OutOfMemory(WireBuffer),
    QueryReplyEmpty {
        query: u32,
    },
    EnginesMalformed,
    MemRegionsMalformed,
    EngineMissing(Engine),
    PatIndexUnknown(UnknownDevice),
    SystemMemoryMissing,
    PlacementBeyondMask {
        instance: u16,
    },
    ObjectIdZero,
    QueueIdZero,
    VmIdZero,
    QueueBanned(QueueId),
    ExecWithoutPoint,
    EventsEnded(RecvError),
    WatchFailed(io::Error),
    WatchUnexpected(WatchId),
    SessionLost(io::Error),
    ValueMismatch {
        place: ReadBackPlace,
        offset: usize,
        found: u64,
        expected: u64,
    },
    StoredReadLengthWrong {
        got: usize,
    },
    ChangeMissing {
        offset: u64,
        expected: u64,
        changes: Vec<(u64, usize)>,
    },
    ChangesMalformed(WireError),
    ReadBackDiffers,
    ChangeUnexpected {
        offset: u64,
    },
    LogUnread(ReadError),
    CopyEngineOff {
        step: String,
        errno: Option<u32>,
    },
    MemfdUncreated(rustix::io::Errno),
    MemfdLengthOutOfRange(TryFromIntError),
    MemfdUnsized(io::Error),
    MemfdMapFailed(MmapRegionError),
    MemfdUnread(VolatileMemoryError),
    MemoryBindRefused(MemoryError),
    MemoryUnbindRefused(MemoryError),
    ObjectFileUnread(ObjectFileError),
    MappingLengthOutOfRange(TryFromIntError),
    ObjectMapFailed(MmapRegionError),
    MappingUnread(VolatileMemoryError),
}

impl fmt::Display for StepFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StepFailure::ExecutorUnopened { render, .. } => {
                write!(f, "cannot open the executor of {}", render.display())
            }
            StepFailure::IdentityUnread(_) => f.write_str("cannot read the identity of the device"),
            StepFailure::SessionUnopened(_) => f.write_str("cannot open the session"),
            StepFailure::Ioctl { cmd, .. } => write!(f, "the ioctl {cmd:#x} failed"),
            StepFailure::BindQueueRefused(_) => {
                f.write_str("the session did not return the default bind queue")
            }
            StepFailure::WatchRefused(_) => f.write_str("the session did not run the watch"),
            StepFailure::WriteRefused(_) => f.write_str("the session did not run the write"),
            StepFailure::ReadRefused(_) => f.write_str("the session did not run the read"),
            StepFailure::ReadChangedRefused(_) => {
                f.write_str("the session did not run the read of changes")
            }
            StepFailure::OutOfMemory(buffer) => write!(f, "no memory for {buffer}"),
            StepFailure::QueryReplyEmpty { query } => {
                write!(f, "the reply to the query {query} has no data")
            }
            StepFailure::EnginesMalformed => f.write_str("the list of engines is malformed"),
            StepFailure::MemRegionsMalformed => {
                f.write_str("the list of memory regions is malformed")
            }
            StepFailure::EngineMissing(engine) => write!(f, "the device has no {engine} engine"),
            StepFailure::PatIndexUnknown(_) => f.write_str("the device has no coherent PAT index"),
            StepFailure::SystemMemoryMissing => {
                f.write_str("the device has no system memory region")
            }
            StepFailure::PlacementBeyondMask { instance } => write!(
                f,
                "the region instance {instance} is beyond the placement mask"
            ),
            StepFailure::ObjectIdZero => f.write_str("the new object has the id 0"),
            StepFailure::QueueIdZero => f.write_str("the queue has the id 0"),
            StepFailure::VmIdZero => f.write_str("the vm has the id 0"),
            StepFailure::QueueBanned(queue) => write!(f, "queue {queue} is banned"),
            StepFailure::ExecWithoutPoint => f.write_str("the exec signals no point of a timeline"),
            StepFailure::EventsEnded(_) => f.write_str("the events of the session ended"),
            StepFailure::WatchFailed(_) => f.write_str("the watch failed"),
            StepFailure::WatchUnexpected(watch) => write!(f, "an event of watch {watch}"),
            StepFailure::SessionLost(_) => f.write_str("the session is lost"),
            StepFailure::ValueMismatch {
                place,
                offset,
                found,
                expected,
            } => write!(
                f,
                "offset {offset} of {place} holds {found:#x}, not {expected:#x}"
            ),
            StepFailure::StoredReadLengthWrong { got } => {
                write!(f, "the read of the stored dword returns {got} bytes")
            }
            StepFailure::ChangeMissing {
                offset,
                expected,
                changes,
            } => write!(
                f,
                "no change of offset {offset} to {expected:#x} in {changes:?}"
            ),
            StepFailure::ChangesMalformed(_) => f.write_str("the list of changes is malformed"),
            StepFailure::ReadBackDiffers => {
                f.write_str("the read returns other bytes than the write wrote")
            }
            StepFailure::ChangeUnexpected { offset } => {
                write!(f, "the read of changes returns a change at offset {offset}")
            }
            StepFailure::LogUnread(_) => f.write_str("cannot read the log of the session"),
            StepFailure::CopyEngineOff { step, errno } => {
                write!(f, "the copy engine turned off at the step {step:?} with ")?;
                match errno {
                    Some(errno) => write!(f, "error number {errno}"),
                    None => f.write_str("no error number"),
                }
            }
            StepFailure::MemfdUncreated(_) => f.write_str("cannot create the memfd"),
            StepFailure::MemfdLengthOutOfRange(_) => {
                f.write_str("the length of the memfd does not fit the type of a size")
            }
            StepFailure::MemfdUnsized(_) => f.write_str("cannot set the size of the memfd"),
            StepFailure::MemfdMapFailed(_) => f.write_str("cannot map the memfd"),
            StepFailure::MemfdUnread(_) => f.write_str("cannot read the mapping of the memfd"),
            StepFailure::MemoryBindRefused(_) => f.write_str("the bind of the memfd failed"),
            StepFailure::MemoryUnbindRefused(_) => f.write_str("the unbind of the memfd failed"),
            StepFailure::ObjectFileUnread(_) => {
                f.write_str("cannot get the file of the object from the session")
            }
            StepFailure::MappingLengthOutOfRange(_) => {
                f.write_str("the length of the object does not fit the type of a size")
            }
            StepFailure::ObjectMapFailed(_) => f.write_str("cannot map the object"),
            StepFailure::MappingUnread(_) => f.write_str("cannot read the mapping of the object"),
        }
    }
}

impl Error for StepFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            StepFailure::ExecutorUnopened { source, .. } => Some(source),
            StepFailure::Ioctl { source, .. } => Some(source),
            StepFailure::IdentityUnread(source)
            | StepFailure::SessionUnopened(source)
            | StepFailure::WatchFailed(source)
            | StepFailure::SessionLost(source)
            | StepFailure::MemfdUnsized(source) => Some(source),
            StepFailure::BindQueueRefused(source)
            | StepFailure::WatchRefused(source)
            | StepFailure::WriteRefused(source)
            | StepFailure::ReadRefused(source)
            | StepFailure::ReadChangedRefused(source) => Some(source),
            StepFailure::ChangesMalformed(source) => Some(source),
            StepFailure::PatIndexUnknown(source) => Some(source),
            StepFailure::EventsEnded(source) => Some(source),
            StepFailure::LogUnread(source) => Some(source),
            StepFailure::MemfdUncreated(source) => Some(source),
            StepFailure::MemfdLengthOutOfRange(source)
            | StepFailure::MappingLengthOutOfRange(source) => Some(source),
            StepFailure::MemfdMapFailed(source) | StepFailure::ObjectMapFailed(source) => {
                Some(source)
            }
            StepFailure::MemfdUnread(source) | StepFailure::MappingUnread(source) => Some(source),
            StepFailure::MemoryBindRefused(source) | StepFailure::MemoryUnbindRefused(source) => {
                Some(source)
            }
            StepFailure::ObjectFileUnread(source) => Some(source),
            StepFailure::OutOfMemory(_)
            | StepFailure::QueryReplyEmpty { .. }
            | StepFailure::EnginesMalformed
            | StepFailure::MemRegionsMalformed
            | StepFailure::EngineMissing(_)
            | StepFailure::SystemMemoryMissing
            | StepFailure::PlacementBeyondMask { .. }
            | StepFailure::ObjectIdZero
            | StepFailure::QueueIdZero
            | StepFailure::VmIdZero
            | StepFailure::QueueBanned(_)
            | StepFailure::ExecWithoutPoint
            | StepFailure::WatchUnexpected(_)
            | StepFailure::ValueMismatch { .. }
            | StepFailure::StoredReadLengthWrong { .. }
            | StepFailure::ChangeMissing { .. }
            | StepFailure::ReadBackDiffers
            | StepFailure::ChangeUnexpected { .. }
            | StepFailure::CopyEngineOff { .. } => None,
        }
    }
}
