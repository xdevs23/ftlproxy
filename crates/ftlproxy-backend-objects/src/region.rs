// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::{CallError, ObjectFileError};
use ftlproxy_residency::{ExecutorForm, Source};
use ftlproxy_wire::session::ObjectId;

use super::{Failure, MapRefusal, Objects, SessionOps};

impl<R: HostVendor, S: SessionOps + ?Sized> Objects<R, S> {
    /// # Errors
    /// Fails with [`Failure::MapRefused`] when the object cannot be mapped.
    pub fn map(&mut self, session: &mut S, object: ObjectId) -> Result<u64, Failure> {
        let refused = |refusal| Failure::MapRefused { object, refusal };
        let region = self
            .region
            .as_ref()
            .ok_or_else(|| refused(MapRefusal::NoRegion))?;
        let resident = self
            .residents
            .get_mut(&object)
            .ok_or_else(|| refused(MapRefusal::UnknownObject))?;
        if matches!(resident.executor_form(), ExecutorForm::Object)
            && let Some(session) = session.in_process()
        {
            let file = session.object_file(object).map_err(|error| match error {
                ObjectFileError::Offset(errno) => CallError::Refused(errno),
                ObjectFileError::Lost | ObjectFileError::UnknownObject(_) => CallError::Lost,
            })?;
            let source = Source {
                file: &file.file,
                offset: file.offset,
                len: file.len,
            };
            return Ok(region.map(object, &source).map_err(CallError::Refused)?);
        }
        let mappable = resident
            .mappable()
            .ok_or_else(|| refused(MapRefusal::NotMappable))?;
        let source = mappable.source(session.as_session(), object)?;
        Ok(region.map(object, &source).map_err(CallError::Refused)?)
    }
}
