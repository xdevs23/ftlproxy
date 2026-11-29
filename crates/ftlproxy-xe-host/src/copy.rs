// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use ftlproxy_host_driver::Node;
use ftlproxy_host_driver::bind::BindError;
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
use ftlproxy_wire::Errno;

use crate::commands::{
    MEM_COPY_MAX_WIDTH, MEM_COPY_PAGE, MEM_COPY_PITCH, MI_BATCH_BUFFER_END, MI_NOOP,
};
use session::CopySession;

mod batch;
mod device;
mod places;
mod session;
mod staging;
#[cfg(test)]
mod tests;

const PIECE: u64 = MEM_COPY_MAX_WIDTH * MEM_COPY_PAGE / MEM_COPY_PITCH * MEM_COPY_PITCH;
const COMMANDS_PER_COPY: u64 = 3;
const MEM_COPY_DWORDS: u64 = 10;
const END: [u32; 2] = [MI_BATCH_BUFFER_END, MI_NOOP];
const BATCH_ALIGN: u64 = 8;
const STAGING_LEN: u64 = (PIECE
    + MEM_COPY_PAGE
    + BATCH_ALIGN
    + 4 * (COMMANDS_PER_COPY * MEM_COPY_DWORDS + END.len() as u64))
    .next_power_of_two();
const OBJECT_ALIGN: u64 = 2 << 20;
const STAGING_VA: u64 = OBJECT_ALIGN;
const OBJECTS_VA: u64 = (STAGING_VA + STAGING_LEN).next_multiple_of(OBJECT_ALIGN);
const BIND_ALIGN: u64 = 64 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyError {
    Query(Errno),
    MalformedQuery,
    CreateVm(Errno),
    CreateQueue(Errno),
    CreateTimeline(Errno),
    MapStaging(Errno),
    Bind(Errno),
    Exec(Errno),
    Wait(Errno),
    ReadBan(Errno),
    Banned,
    OutOfMemory,
}

impl From<BindError> for CopyError {
    fn from(error: BindError) -> CopyError {
        match error {
            BindError::TooManyOperations => CopyError::OutOfMemory,
            BindError::Refused(errno) | BindError::Unfinished(errno) => CopyError::Bind(errno),
        }
    }
}

impl From<CopyError> for CopyFailure {
    fn from(error: CopyError) -> CopyFailure {
        let (step, errno) = match error {
            CopyError::Query(errno) => ("query", Some(errno)),
            CopyError::MalformedQuery => ("query", None),
            CopyError::CreateVm(errno) => ("create_vm", Some(errno)),
            CopyError::CreateQueue(errno) => ("create_queue", Some(errno)),
            CopyError::CreateTimeline(errno) => ("create_timeline", Some(errno)),
            CopyError::MapStaging(errno) => ("map_staging", Some(errno)),
            CopyError::Bind(errno) => ("bind", Some(errno)),
            CopyError::Exec(errno) => ("exec", Some(errno)),
            CopyError::Wait(errno) => ("wait", Some(errno)),
            CopyError::ReadBan(errno) => ("read_ban", Some(errno)),
            CopyError::Banned => ("banned", None),
            CopyError::OutOfMemory => ("allocate", None),
        };
        CopyFailure { step, errno }
    }
}

impl fmt::Display for CopyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        CopyFailure::from(*self).fmt(f)
    }
}

impl Error for CopyError {}

pub(crate) fn open(node: &Arc<dyn Node>) -> Result<Option<Box<dyn CopyEngine>>, CopyError> {
    let session = CopySession::open(node)?;
    Ok(session.map(|session| Box::new(session) as Box<dyn CopyEngine>))
}
