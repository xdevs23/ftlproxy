// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::ops::Range as Span;

use ftlproxy_causes::NextStep;
use ftlproxy_core::walk::Signal;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{ObjectId, SessionVm};

use crate::Node;
use crate::unknown_device::UnknownDevice;

pub trait BindCompletion: Send {
    fn signal(&self) -> Signal;

    /// # Errors
    ///
    /// Fails with the error number of the driver.
    fn wait(self: Box<Self>, node: &dyn Node) -> Result<(), Errno>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryMap {
    start: usize,
    addr: u64,
    range: u64,
    read_only: bool,
    executable: bool,
}

impl MemoryMap {
    /// # Safety
    ///
    /// The bytes must remain mapped, readable and, unless `read_only`, writable, for as long as a
    /// VM maps them through a bind of the map, so that the GPU accesses no other memory through
    /// that range.
    #[must_use]
    pub unsafe fn new(
        start: usize,
        addr: u64,
        range: u64,
        read_only: bool,
        executable: bool,
    ) -> MemoryMap {
        MemoryMap {
            start,
            addr,
            range,
            read_only,
            executable,
        }
    }

    #[must_use]
    pub fn start(&self) -> usize {
        self.start
    }

    #[must_use]
    pub fn addr(&self) -> u64 {
        self.addr
    }

    #[must_use]
    pub fn range(&self) -> u64 {
        self.range
    }

    #[must_use]
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    #[must_use]
    pub fn executable(&self) -> bool {
        self.executable
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindError {
    TooManyOperations,
    Refused(Errno),
    Unfinished(Errno),
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BindError::TooManyOperations => f.write_str("the bind has too many operations"),
            BindError::Refused(errno) => write!(f, "the driver refused the bind: {errno:?}"),
            BindError::Unfinished(errno) => write!(f, "the wait for the bind failed: {errno:?}"),
        }
    }
}

impl Error for BindError {}

impl NextStep for BindError {
    fn next_step(&self) -> &'static str {
        match self {
            BindError::TooManyOperations => "split the bind into binds of fewer operations",
            BindError::Refused(_) => "check the kernel log for why the driver refused the bind",
            BindError::Unfinished(_) => "check the kernel log for a hang or a reset of the GPU",
        }
    }
}

pub trait MemoryBinder: Send {
    /// # Errors
    ///
    /// Fails with [`MemoryBindError`], with a refused bind for a VM that the files of the driver
    /// do not have.
    fn bind(&mut self, vm: SessionVm, maps: &[MemoryMap]) -> Result<(), MemoryBindError>;

    /// # Errors
    ///
    /// Fails with [`BindError`], refused with `EOPNOTSUPP` for a driver without binds of the host,
    /// and with `EINVAL` for a VM that the files of the driver do not have.
    fn unbind(&mut self, vm: SessionVm, spans: &[Span<u64>]) -> Result<(), BindError>;

    /// # Errors
    ///
    /// Fails with [`BindError`] when releasing driver-side handles fails.
    fn on_unmapped(&mut self, _: SessionVm, _: &[Span<u64>]) -> Result<(), BindError> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryBindError {
    DeviceQuery(Errno),
    NoCoherentMapping,
    UnknownDevice(UnknownDevice),
    Unreachable,
    Bind(BindError),
}

impl fmt::Display for MemoryBindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MemoryBindError::DeviceQuery(errno) => {
                write!(f, "the query of the device failed: {errno:?}")
            }
            MemoryBindError::NoCoherentMapping => {
                f.write_str("the driver has no way to map memory coherent with the CPU")
            }
            MemoryBindError::UnknownDevice(_) => f.write_str(
                "the vendor does not know how the device maps memory coherent with the CPU",
            ),
            MemoryBindError::Unreachable => {
                f.write_str("the driver cannot reach every page of the memory")
            }
            MemoryBindError::Bind(_) => f.write_str("the bind of the memory failed"),
        }
    }
}

impl Error for MemoryBindError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            MemoryBindError::UnknownDevice(unknown) => Some(unknown),
            MemoryBindError::Bind(error) => Some(error),
            MemoryBindError::DeviceQuery(_)
            | MemoryBindError::NoCoherentMapping
            | MemoryBindError::Unreachable => None,
        }
    }
}

impl NextStep for MemoryBindError {
    fn next_step(&self) -> &'static str {
        match self {
            MemoryBindError::DeviceQuery(_) => "check the kernel log for an error of the driver",
            MemoryBindError::NoCoherentMapping => {
                "run on a device whose driver maps memory of a process coherent with the CPU"
            }
            MemoryBindError::UnknownDevice(_) => {
                "report this line as a defect of the vendor, which does not know the device yet"
            }
            MemoryBindError::Unreachable => {
                "bind only pages that a shared mapping of a file has inside the file"
            }
            MemoryBindError::Bind(error) => error.next_step(),
        }
    }
}

pub trait GuestBindRewrite {
    /// # Errors
    ///
    /// Fails with the error number that the bind fails with in the guest.
    fn rewrite_guest_bind(
        &self,
        args: &[u8],
        segments: &[u8],
        objects: &mut dyn GuestRamObjects,
    ) -> Result<RewrittenBind, Errno>;
}

pub trait GuestRamObjects {
    fn is_in_guest_ram(&mut self, object: ObjectId) -> bool;

    /// # Errors
    ///
    /// Fails with the error number that the bind fails with in the guest.
    fn map_pages(
        &mut self,
        object: ObjectId,
        offset: u64,
        range: u64,
        addr: u64,
        read_only: bool,
        executable: bool,
    ) -> Result<Vec<MemoryMap>, Errno>;

    fn mapped_spans(&mut self, object: ObjectId) -> Vec<Span<u64>>;

    fn unmap(&mut self, span: Span<u64>);

    /// # Errors
    ///
    /// Fails with the error number that the bind fails with in the guest.
    fn finish_operation(&mut self) -> Result<(), Errno>;
}

pub enum RewrittenBind {
    Ioctl { args: Vec<u8>, segments: Vec<u8> },
    MemoryOnly { args: Vec<u8> },
}
