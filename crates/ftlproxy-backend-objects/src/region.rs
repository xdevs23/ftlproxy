// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::character::Memory;
use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::{CallError, ObjectFileError};
use ftlproxy_residency::{ExecutorForm, Source};
use ftlproxy_wire::Errno;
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
                file: file.file,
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

    /// Maps the first `len` bytes of the host file of the session, which stay mapped until
    /// [`Objects::unmap_file`] or the end of the session, and tells whether the mapping writes. A
    /// host file mapped already keeps its mapping.
    ///
    /// # Errors
    ///
    /// Fails with `ENODEV` without a shared memory region, for a host file that does not map, and
    /// for a session that has no host file in this process, as
    /// [`SessionRegion::kept_file`](ftlproxy_backend_region::SessionRegion::kept_file) fails, as
    /// [`InProcess::file_mapping`](ftlproxy_executor::InProcess::file_mapping) fails, and as
    /// [`SessionRegion::map_file`](ftlproxy_backend_region::SessionRegion::map_file) fails.
    pub fn map_file(&mut self, session: &mut S, len: u64) -> Result<(u64, bool), Failure> {
        let no_device = CallError::Refused(Errno::ENODEV);
        if self.registry.maps() == Memory::Nothing {
            return Err(no_device.into());
        }
        let region = self.region.as_ref().ok_or_else(|| no_device.clone())?;
        if let Some(kept) = region.kept_file(len).map_err(CallError::Refused)? {
            return Ok(kept);
        }
        let mapping = session.in_process().ok_or(no_device)?.file_mapping(len)?;
        let source = Source {
            file: mapping.file,
            offset: 0,
            len,
        };
        let offset = (region.map_file(&source, mapping.writable)).map_err(CallError::Refused)?;
        self.file_mapped = true;
        Ok((offset, mapping.writable))
    }
}

impl<R, S: SessionOps + ?Sized> Objects<R, S> {
    /// Removes the mapping of the host file of the session, if it has one.
    pub fn unmap_file(&mut self) {
        if let Some(region) = &self.region
            && std::mem::take(&mut self.file_mapped)
        {
            region.unmap_file();
        }
    }
}
