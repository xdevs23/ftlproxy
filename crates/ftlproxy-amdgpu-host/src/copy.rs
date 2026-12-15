// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use ftlproxy_host_driver::Node;
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
use ftlproxy_wire::Errno;

use session::CopySession;

mod device;
mod ib;
mod places;
mod session;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyError {
    Query(Errno),
    MalformedQuery,
    Reopen(Errno),
    CreateCtx(Errno),
    CreateTimeline(Errno),
    CreateStaging(Errno),
    MapStaging(Errno),
    MapVa(Errno),
    UnmapVa(Errno),
    Export(Errno),
    Import(Errno),
    Close(Errno),
    StagingIo(Errno),
    Submit(Errno),
    Wait(Errno),
    QueryReset(Errno),
    Reset,
    InvalidRange,
    OutOfVaSpace,
    IbOverflow,
    TimelineOverflow,
    OutOfMemory,
}

impl From<CopyError> for CopyFailure {
    fn from(error: CopyError) -> CopyFailure {
        let (step, errno) = match error {
            CopyError::Query(errno) => ("query", Some(errno)),
            CopyError::MalformedQuery => ("query", None),
            CopyError::Reopen(errno) => ("reopen", Some(errno)),
            CopyError::CreateCtx(errno) => ("create_ctx", Some(errno)),
            CopyError::CreateTimeline(errno) => ("create_timeline", Some(errno)),
            CopyError::CreateStaging(errno) => ("create_staging", Some(errno)),
            CopyError::MapStaging(errno) => ("map_staging", Some(errno)),
            CopyError::MapVa(errno) => ("map_va", Some(errno)),
            CopyError::UnmapVa(errno) => ("unmap_va", Some(errno)),
            CopyError::Export(errno) => ("export", Some(errno)),
            CopyError::Import(errno) => ("import", Some(errno)),
            CopyError::Close(errno) => ("close", Some(errno)),
            CopyError::StagingIo(errno) => ("staging_io", Some(errno)),
            CopyError::Submit(errno) => ("submit", Some(errno)),
            CopyError::Wait(errno) => ("wait", Some(errno)),
            CopyError::QueryReset(errno) => ("query_reset", Some(errno)),
            CopyError::Reset => ("reset", None),
            CopyError::InvalidRange => ("range", None),
            CopyError::OutOfVaSpace => ("va_space", None),
            CopyError::IbOverflow => ("ib", None),
            CopyError::TimelineOverflow => ("timeline", None),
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
