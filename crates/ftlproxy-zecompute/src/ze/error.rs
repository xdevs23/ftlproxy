// SPDX-License-Identifier: GPL-3.0-only

use std::alloc::LayoutError;
use std::error::Error;
use std::ffi::FromBytesUntilNulError;
use std::fmt;

use ftlproxy_levelzero::ze;

use super::LOADER;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ZeFailure(pub(crate) ze::ZeResult);

pub(super) fn check(result: ze::ZeResult) -> Result<(), ZeFailure> {
    match result.known() {
        Some(ze::ZeKnownResult::Success) => Ok(()),
        _ => Err(ZeFailure(result)),
    }
}

impl fmt::Display for ZeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ZeFailure(result) = self;
        match result.known() {
            Some(code) => write!(f, "{code:?} ({:#010x})", result.0),
            None => write!(f, "ze_result_t {:#010x}", result.0),
        }
    }
}

impl Error for ZeFailure {}

#[derive(Debug)]
pub(crate) enum ZeError {
    Load(libloading::Error),
    Drivers(ZeFailure),
    Devices(ZeFailure),
    NoGpu,
    Name(FromBytesUntilNulError),
    QueueGroups(ZeFailure),
    NoComputeGroup,
    Context(ZeFailure),
    CommandList(ZeFailure),
    Module {
        result: ZeFailure,
        log: Option<String>,
    },
    Kernel(ZeFailure),
    Allocation(ZeFailure),
    Size(LayoutError),
    NullAllocation,
    CopyLength {
        to: usize,
        from: usize,
    },
    Copy(ZeFailure),
    Arguments(ZeFailure),
    Groups {
        items: u32,
        group: u32,
    },
    Launch(ZeFailure),
    Wait(ZeFailure),
    InUse,
}

impl fmt::Display for ZeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ZeError::Load(_) => write!(f, "loading {LOADER} failed"),
            ZeError::Drivers(_) => write!(f, "listing the drivers of GPUs failed"),
            ZeError::Devices(_) => write!(f, "listing a device or its properties failed"),
            ZeError::NoGpu => write!(f, "no Level Zero driver has a GPU"),
            ZeError::Name(_) => write!(f, "the name of the device is not a C string"),
            ZeError::QueueGroups(_) => write!(f, "listing the command queue groups failed"),
            ZeError::NoComputeGroup => write!(f, "no command queue group of the GPU computes"),
            ZeError::Context(_) => write!(f, "creating the context failed"),
            ZeError::CommandList(_) => write!(f, "creating the command list failed"),
            ZeError::Module { log: None, .. } => write!(f, "building the module failed"),
            ZeError::Module { log: Some(log), .. } => {
                write!(f, "building the module failed with the log {log:?}")
            }
            ZeError::Kernel(_) => write!(f, "creating the kernel failed"),
            ZeError::Allocation(_) => write!(f, "allocating a buffer failed"),
            ZeError::Size(_) => write!(f, "the buffer does not fit the address space"),
            ZeError::NullAllocation => write!(f, "the driver allocated a buffer at address 0"),
            ZeError::CopyLength { to, from } => {
                write!(f, "a copy of {from} elements to a buffer of {to}")
            }
            ZeError::Copy(_) => write!(f, "appending a copy failed"),
            ZeError::Arguments(_) => write!(f, "setting the arguments of the kernel failed"),
            ZeError::Groups { items, group } => {
                write!(
                    f,
                    "{items} work items are not a whole number of groups of {group}"
                )
            }
            ZeError::Launch(_) => write!(f, "appending the launch of the kernel failed"),
            ZeError::Wait(_) => write!(f, "waiting for the commands failed"),
            ZeError::InUse => write!(f, "commands that were not waited for may use the buffer"),
        }
    }
}

impl ZeError {
    pub(crate) fn call_result(&self) -> Option<&ZeFailure> {
        match self {
            ZeError::Drivers(result)
            | ZeError::Devices(result)
            | ZeError::QueueGroups(result)
            | ZeError::Context(result)
            | ZeError::CommandList(result)
            | ZeError::Module { result, .. }
            | ZeError::Kernel(result)
            | ZeError::Allocation(result)
            | ZeError::Copy(result)
            | ZeError::Arguments(result)
            | ZeError::Launch(result)
            | ZeError::Wait(result) => Some(result),
            ZeError::Load(_)
            | ZeError::Name(_)
            | ZeError::Size(_)
            | ZeError::NoGpu
            | ZeError::NoComputeGroup
            | ZeError::NullAllocation
            | ZeError::CopyLength { .. }
            | ZeError::Groups { .. }
            | ZeError::InUse => None,
        }
    }
}

impl Error for ZeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ZeError::Load(error) => Some(error),
            ZeError::Name(error) => Some(error),
            ZeError::Size(error) => Some(error),
            _ => self.call_result().map(|result| result as &dyn Error),
        }
    }
}
