// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::error::Error;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::{fmt, io};

use ftlproxy_host_driver::wire_errno_from_raw;
use ftlproxy_log::Cause;
use ftlproxy_wire::session::{
    ChangeList, Executed, ExportId, Fence, ObjectId, QueueWatch, Range, RangeList, SessionEvent,
    SessionReply, SessionRequest, TimelineId, Watch, WatchId,
};
use ftlproxy_wire::{DeviceIdentity, Errno, Health, SessionId};

mod denied;
mod in_process;
#[cfg(test)]
mod tests;

pub use denied::{Denied, DeniedUse};

pub use in_process::{
    BindCall, GpuAccess, InProcess, InProcessExecutor, InProcessSession, MemoryBind, MemoryChange,
    MemoryError, MemoryRun, MemoryWatch, ObjectFile, ObjectFileError, RunFault, whole_pages,
};

pub const TRANSFER_LEN: usize = 16 << 20;

pub trait DisplayFiles: Send + Sync {
    /// Duplicates the exported `dma-buf` file descriptor for `export`.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` if `export` is absent, or with an OS error if duplicating the file
    /// descriptor fails.
    fn redeem_buffer(&self, export: ExportId) -> Result<OwnedFd, Errno>;

    /// Duplicates the exported `drm_syncobj` file descriptor for `timeline`.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` if `timeline` is absent, or with an OS error if duplicating the file
    /// descriptor fails.
    fn redeem_timeline(&self, timeline: TimelineId) -> Result<OwnedFd, Errno>;

    /// Releases `timeline`, removing its exported syncobj file descriptor from the executor.
    fn release_timeline(&self, timeline: TimelineId);
}

pub trait Executor: Send + Sync {
    /// # Errors
    ///
    /// Fails when the device cannot be queried.
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno>;

    /// # Errors
    ///
    /// Fails when the executor cannot open a session, such as for a device that is gone.
    fn open(&self, events: Events) -> Result<Box<dyn Session>, Errno>;

    fn health(&self) -> Health;

    fn replies(&self) -> bool;

    fn runs_work(&self) -> bool {
        false
    }

    /// Releases an export that a session of the executor made with [`Session::export`]. The
    /// objects that sessions imported from it remain.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for an export that the executor does not have, and with `EOPNOTSUPP`
    /// for an executor without exports.
    fn release_export(&self, export: ExportId) -> Result<(), Errno>;

    /// Returns the host-local display export file access capability if this executor supports
    /// zero-copy display export.
    fn display_files(&self) -> Option<&dyn DisplayFiles>;
}

impl<E: Executor + ?Sized> Executor for Box<E> {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        (**self).identity()
    }

    fn open(&self, events: Events) -> Result<Box<dyn Session>, Errno> {
        (**self).open(events)
    }

    fn health(&self) -> Health {
        (**self).health()
    }

    fn replies(&self) -> bool {
        (**self).replies()
    }

    fn runs_work(&self) -> bool {
        (**self).runs_work()
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        (**self).release_export(export)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        (**self).display_files()
    }
}

impl<E: Executor + ?Sized> Executor for Arc<E> {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        (**self).identity()
    }

    fn open(&self, events: Events) -> Result<Box<dyn Session>, Errno> {
        (**self).open(events)
    }

    fn health(&self) -> Health {
        (**self).health()
    }

    fn replies(&self) -> bool {
        (**self).replies()
    }

    fn runs_work(&self) -> bool {
        (**self).runs_work()
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        (**self).release_export(export)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        (**self).display_files()
    }
}

impl<E: InProcessExecutor + ?Sized> InProcessExecutor for Box<E> {
    fn open_in_process(&self, events: Events) -> Result<Box<dyn InProcessSession>, Errno> {
        (**self).open_in_process(events)
    }
}

pub type Events = Arc<dyn Fn(SessionEvent) + Send + Sync>;

#[must_use]
pub fn discard_events() -> Events {
    Arc::new(|_| {})
}

pub struct DeferredBind {
    wait: Option<Box<dyn FnOnce() -> Result<(), Errno> + Send>>,
}

impl DeferredBind {
    #[must_use]
    pub fn new(wait: impl FnOnce() -> Result<(), Errno> + Send + 'static) -> DeferredBind {
        DeferredBind {
            wait: Some(Box::new(wait)),
        }
    }

    /// # Errors
    ///
    /// Fails with the error reported while waiting for the bind to finish.
    pub fn wait(mut self) -> Result<(), Errno> {
        self.wait.take().map_or(Ok(()), |wait| wait())
    }
}

impl Drop for DeferredBind {
    fn drop(&mut self) {
        if let Some(wait) = self.wait.take() {
            match wait() {
                Ok(()) | Err(_) => {}
            }
        }
    }
}

impl fmt::Debug for DeferredBind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeferredBind(..)")
    }
}

#[derive(Debug)]
pub struct CallOutcome {
    pub executed: Executed<Vec<u8>>,
    pub deferred_bind: Option<DeferredBind>,
}

pub trait Session: Send {
    fn id(&self) -> SessionId;

    /// # Errors
    ///
    /// Fails with the error of the request, or with [`CallError::Lost`] once the session is lost.
    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError>;

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn call(
        &mut self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
    ) -> Result<Executed<Vec<u8>>, CallError> {
        match self.run(SessionRequest::Call { nr, args, segments })? {
            SessionReply::Executed(executed) => Ok(executed),
            _ => Err(unexpected()),
        }
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn call_deferred(
        &mut self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
    ) -> Result<CallOutcome, CallError> {
        Ok(CallOutcome {
            executed: self.call(nr, args, segments)?,
            deferred_bind: None,
        })
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn read(&mut self, range: Range) -> Result<Vec<u8>, CallError> {
        match self.run(SessionRequest::Read(range))? {
            SessionReply::Bytes(bytes) => Ok(bytes),
            _ => Err(unexpected()),
        }
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn write(&mut self, changes: ChangeList<&[u8]>) -> Result<(), CallError> {
        done(&self.run(SessionRequest::Write(changes))?)
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn read_changed(&mut self, ranges: RangeList<&[u8]>) -> Result<Vec<u8>, CallError> {
        match self.run(SessionRequest::ReadChanged(ranges))? {
            SessionReply::Changes(list) => Ok(list),
            _ => Err(unexpected()),
        }
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn watch(&mut self, watch: Watch) -> Result<(), CallError> {
        done(&self.run(SessionRequest::Watch(watch))?)
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn watch_queue(&mut self, watch: QueueWatch) -> Result<(), CallError> {
        done(&self.run(SessionRequest::WatchQueue(watch))?)
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn cancel_watch(&mut self, watch: WatchId) -> Result<(), CallError> {
        done(&self.run(SessionRequest::CancelWatch { watch })?)
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn export(&mut self, object: ObjectId) -> Result<ExportId, CallError> {
        match self.run(SessionRequest::Export(object))? {
            SessionReply::Exported(export) => Ok(export),
            _ => Err(unexpected()),
        }
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn import(&mut self, export: ExportId) -> Result<ObjectId, CallError> {
        match self.run(SessionRequest::Import(export))? {
            SessionReply::Imported(object) => Ok(object),
            _ => Err(unexpected()),
        }
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn export_timeline(&mut self) -> Result<TimelineId, CallError> {
        match self.run(SessionRequest::ExportTimeline)? {
            SessionReply::TimelineExported(timeline) => Ok(timeline),
            _ => Err(unexpected()),
        }
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn signal_timeline(
        &mut self,
        timeline: TimelineId,
        point: u64,
        after: Option<Fence>,
    ) -> Result<(), CallError> {
        done(&self.run(SessionRequest::SignalTimeline {
            timeline,
            point,
            after,
        })?)
    }

    /// # Errors
    ///
    /// Fails as [`Session::run`] fails.
    fn watch_timeline(&mut self, timeline: TimelineId, point: u64) -> Result<(), CallError> {
        done(&self.run(SessionRequest::WatchTimeline { timeline, point })?)
    }
}

fn done(reply: &SessionReply<Vec<u8>>) -> Result<(), CallError> {
    match reply {
        SessionReply::Done => Ok(()),
        _ => Err(unexpected()),
    }
}

fn unexpected() -> CallError {
    CallError::Refused(Errno::EIO)
}

#[derive(Clone, Debug)]
pub enum CallError {
    Lost,
    Refused(Errno),
    Denied(Arc<Denied>),
}

impl CallError {
    #[must_use]
    pub fn errno(&self) -> Errno {
        match self {
            CallError::Lost => Errno::ECANCELED,
            CallError::Refused(errno) => *errno,
            CallError::Denied(denied) => denied.errno(),
        }
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::Lost => f.write_str("the session is lost"),
            CallError::Refused(errno) => write!(f, "refused: {}", io_error(*errno)),
            CallError::Denied(_) => f.write_str("denied by the host policy"),
        }
    }
}

impl Error for CallError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            CallError::Denied(denied) => Some(&**denied),
            CallError::Lost | CallError::Refused(_) => None,
        }
    }
}

impl From<Errno> for CallError {
    fn from(errno: Errno) -> CallError {
        CallError::Refused(errno)
    }
}

impl From<Denied> for CallError {
    fn from(denied: Denied) -> CallError {
        CallError::Denied(Arc::new(denied))
    }
}

impl From<DeniedUse> for CallError {
    fn from(denied: DeniedUse) -> CallError {
        Denied::Use(denied).into()
    }
}

impl From<CallError> for Cause {
    fn from(error: CallError) -> Cause {
        match error {
            CallError::Lost => Cause::Lost,
            CallError::Refused(errno) => Cause::Refused { errno: errno.get() },
            CallError::Denied(denied) => Cause::from(&*denied),
        }
    }
}

#[must_use]
pub fn errno(error: &io::Error) -> Errno {
    error.raw_os_error().map_or(Errno::EIO, wire_errno_from_raw)
}

#[must_use]
pub fn io_error(errno: Errno) -> io::Error {
    io::Error::from_raw_os_error(errno.raw_os_error())
}
