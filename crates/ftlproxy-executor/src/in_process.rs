// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs::File;
use std::num::NonZeroU64;
use std::sync::Arc;

use ftlproxy_host_driver::bind::{BindError, MemoryBindError};
use ftlproxy_wire::session::{Executed, ObjectId, SessionVm, Watch};
use ftlproxy_wire::{Errno, SessionFile};
use vm_memory::MmapRegion;

use crate::{CallError, CallOutcome, Events, Executor, Session, SessionGroup, io_error};

pub trait InProcessExecutor: Executor {
    /// # Errors
    ///
    /// Fails as [`Executor::open`] fails.
    fn open_in_process(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno>;
}

pub trait InProcessSession: Session + InProcess {}

impl<S: Session + InProcess + ?Sized> InProcessSession for S {}

pub trait InProcess {
    /// # Errors
    ///
    /// Fails with [`MemoryError`].
    fn bind_memory(&mut self, bind: MemoryBind) -> Result<(), MemoryError>;

    /// # Errors
    ///
    /// Fails when the call or one of its runs is invalid, or as [`Session::call`] fails.
    fn bind_call(&mut self, call: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError>;

    /// # Errors
    ///
    /// Fails as [`InProcess::bind_call`] fails.
    fn bind_call_deferred(&mut self, call: BindCall<'_>) -> Result<CallOutcome, CallError> {
        Ok(CallOutcome::Ready(self.bind_call(call)?))
    }

    /// # Errors
    ///
    /// Fails as [`Session::watch`] fails, or with `EINVAL` when the watch lies outside `memory`.
    fn watch_memory(&mut self, watch: Watch, memory: MemoryWatch) -> Result<(), CallError>;

    /// # Errors
    ///
    /// Fails with [`MemoryError`].
    fn unbind(&mut self, vm: SessionVm, addr: u64, len: u64) -> Result<(), MemoryError>;

    /// # Errors
    ///
    /// Fails with [`ObjectFileError`].
    fn object_file(&mut self, object: ObjectId) -> Result<ObjectFile, ObjectFileError>;

    /// The host file of the session, for a shared mapping of its first `len` bytes, whose memory
    /// the calls of the session prepared.
    ///
    /// # Errors
    ///
    /// Fails with [`CallError::Lost`] once the session is lost, with the error of the host kernel
    /// when it refuses the mapping, and by default with `ENODEV` for a session without a host file
    /// of its own.
    fn file_mapping(&mut self, _len: u64) -> Result<FileMapping, CallError> {
        Err(CallError::Refused(Errno::ENODEV))
    }
}

#[derive(Debug)]
pub struct MemoryBind {
    pub vm: SessionVm,
    pub runs: Vec<MemoryRun>,
    pub access: GpuAccess,
}

#[derive(Debug)]
pub struct BindCall<'a> {
    pub nr: u32,
    pub vm: SessionVm,
    pub changes: Vec<MemoryChange>,
    pub args: &'a [u8],
    pub segments: &'a [u8],
    pub max_return_segments: u32,
}

#[derive(Clone, Debug)]
pub enum MemoryChange {
    Map { run: MemoryRun, access: GpuAccess },
    Unmap(std::ops::Range<u64>),
}

#[derive(Clone, Debug)]
pub struct MemoryWatch {
    pub memory: Arc<MmapRegion>,
    pub offset: usize,
}

#[derive(Clone, Debug)]
pub struct MemoryRun {
    pub memory: Arc<MmapRegion>,
    pub offset: usize,
    pub len: usize,
    pub addr: u64,
}

impl MemoryRun {
    /// # Errors
    ///
    /// Fails with the [`RunFault`] that shows why the run cannot be mapped.
    pub fn check(&self, access: GpuAccess, page: NonZeroU64) -> Result<(), RunFault> {
        let len = self.len as u64;
        if whole_pages(self.addr, len, page).is_none()
            || whole_pages(self.offset as u64, len, page).is_none()
        {
            return Err(RunFault::NotPages);
        }
        let memory = &self.memory;
        if self
            .offset
            .checked_add(self.len)
            .is_none_or(|end| end > memory.size())
        {
            return Err(RunFault::OutsideMapping);
        }
        if !memory.owned() {
            return Err(RunFault::Borrowed);
        }
        if memory.file_offset().is_some() && memory.flags() & libc::MAP_PRIVATE != 0 {
            return Err(RunFault::Private);
        }
        if memory.prot() & libc::PROT_READ == 0 {
            return Err(RunFault::NotReadable);
        }
        if access.writable() && memory.prot() & libc::PROT_WRITE == 0 {
            return Err(RunFault::NotWritable);
        }
        Ok(())
    }
}

#[must_use]
pub fn whole_pages(start: u64, len: u64, page: NonZeroU64) -> Option<std::ops::Range<u64>> {
    let page = page.get();
    let end = start.checked_add(len)?;
    let whole = len != 0 && start.is_multiple_of(page) && len.is_multiple_of(page);
    whole.then_some(start..end)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuAccess {
    Read,
    ReadWrite,
    ReadExecute,
    ReadWriteExecute,
}

impl GpuAccess {
    #[must_use]
    pub fn new(read_only: bool, executable: bool) -> GpuAccess {
        match (read_only, executable) {
            (true, false) => GpuAccess::Read,
            (false, false) => GpuAccess::ReadWrite,
            (true, true) => GpuAccess::ReadExecute,
            (false, true) => GpuAccess::ReadWriteExecute,
        }
    }

    #[must_use]
    pub fn writable(self) -> bool {
        matches!(self, GpuAccess::ReadWrite | GpuAccess::ReadWriteExecute)
    }

    #[must_use]
    pub fn executable(self) -> bool {
        matches!(self, GpuAccess::ReadExecute | GpuAccess::ReadWriteExecute)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryError {
    Lost,
    UnknownVm(SessionVm),
    Run { run: usize, fault: RunFault },
    UnbindRange,
    Bind(MemoryBindError),
    Unbind(BindError),
}

impl MemoryError {
    #[must_use]
    pub fn refused_errno(&self) -> Option<Errno> {
        match self {
            MemoryError::Lost
            | MemoryError::Bind(MemoryBindError::Bind(BindError::Unfinished(_)))
            | MemoryError::Unbind(BindError::Unfinished(_)) => None,
            MemoryError::UnknownVm(_) => Some(Errno::ENOENT),
            MemoryError::UnbindRange | MemoryError::Run { .. } => Some(Errno::EINVAL),
            MemoryError::Bind(MemoryBindError::Unreachable) => Some(Errno::EFAULT),
            MemoryError::Bind(MemoryBindError::NoCoherentMapping) => Some(Errno::EOPNOTSUPP),
            MemoryError::Bind(MemoryBindError::UnknownDevice(_)) => Some(Errno::ENODEV),
            MemoryError::Bind(
                MemoryBindError::DeviceQuery(errno)
                | MemoryBindError::Bind(BindError::Refused(errno)),
            )
            | MemoryError::Unbind(BindError::Refused(errno)) => Some(*errno),
            MemoryError::Bind(MemoryBindError::Bind(BindError::TooManyOperations))
            | MemoryError::Unbind(BindError::TooManyOperations) => Some(Errno::ENOMEM),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunFault {
    NotPages,
    OutsideMapping,
    Borrowed,
    Private,
    NotReadable,
    NotWritable,
}

impl fmt::Display for RunFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RunFault::NotPages => "is not a whole number of pages",
            RunFault::OutsideMapping => "ends past the end of its mapping",
            RunFault::Borrowed => "lies in a mapping that its region does not own",
            RunFault::Private => "lies in a private mapping of a file",
            RunFault::NotReadable => "lies in a mapping that cannot be read",
            RunFault::NotWritable => "lies in a mapping that cannot be written",
        })
    }
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MemoryError::Lost => f.write_str("the session is lost"),
            MemoryError::UnknownVm(SessionVm::Created(vm)) => {
                write!(f, "the session has no vm {vm}")
            }
            MemoryError::UnknownVm(SessionVm::OfFile) => f.write_str("the session has no file vm"),
            MemoryError::Run { run, fault } => write!(f, "run {run} {fault}"),
            MemoryError::UnbindRange => f.write_str("the range is not a whole number of pages"),
            MemoryError::Bind(error) => error.fmt(f),
            MemoryError::Unbind(error) => error.fmt(f),
        }
    }
}

impl Error for MemoryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            MemoryError::Bind(error) => error.source(),
            MemoryError::Unbind(error) => error.source(),
            MemoryError::Lost
            | MemoryError::UnknownVm(_)
            | MemoryError::Run { .. }
            | MemoryError::UnbindRange => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ObjectFile {
    pub file: Arc<File>,
    pub offset: u64,
    pub len: u64,
}

/// The host file of a session, as a shared mapping of its first bytes finds it.
#[derive(Clone, Debug)]
pub struct FileMapping {
    pub file: Arc<File>,
    /// Whether the host kernel lets the mapping write.
    pub writable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFileError {
    Lost,
    UnknownObject(ObjectId),
    Offset(Errno),
}

impl fmt::Display for ObjectFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ObjectFileError::Lost => f.write_str("the session is lost"),
            ObjectFileError::UnknownObject(object) => {
                write!(f, "the session has no object {object}")
            }
            ObjectFileError::Offset(errno) => {
                write!(f, "the kernel gave no offset: {}", io_error(*errno))
            }
        }
    }
}

impl Error for ObjectFileError {}
