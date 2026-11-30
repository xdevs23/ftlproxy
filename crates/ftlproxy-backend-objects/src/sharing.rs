// SPDX-License-Identifier: GPL-3.0-only

use std::collections::hash_map::Entry;

use ftlproxy_core::drm::{GEM_CLOSE, close_object};
use ftlproxy_core::host::HostVendor;
use ftlproxy_residency::ExecutorForm;
use ftlproxy_wire::session::ObjectId;
use ftlproxy_wire::{Errno, ShareId};
use zerocopy::IntoBytes;

use super::shares::{Imported, Share};
use super::{Failure, Objects, SessionOps};

impl<R: HostVendor, S: SessionOps + ?Sized> Objects<R, S> {
    /// Shares the object under the id `share`: an object whose bytes live on the executor through
    /// an export of the executor, one in guest pages through its pages alone.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for an object that the session lacks, with `EEXIST` for a share id that
    /// another share has, and with the error of the export.
    pub fn export(
        &mut self,
        session: &mut S,
        object: ObjectId,
        share: ShareId,
    ) -> Result<(), Failure> {
        let resident = self.residents.get_mut(&object).ok_or(Errno::ENOENT)?;
        let template = resident.share()?;
        let export = match resident.executor_form() {
            ExecutorForm::GuestPages(_) => None,
            ExecutorForm::Synced(_) | ExecutorForm::Object => {
                Some(session.as_session().export(object)?)
            }
        };
        Ok(self.shares.insert(share, Share { export, template })?)
    }

    /// Gives the session an object of its own for the object of the share `share`.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for a share that does not exist, and with the error of the import.
    pub fn import(&mut self, session: &mut S, share: ShareId) -> Result<ObjectId, Failure> {
        let Imported { export, resident } = self.shares.import(share)?;
        let id = match export {
            Some(export) => session.as_session().import(export)?,
            None => self.allocate_object()?,
        };
        let Entry::Vacant(vacant) = self.residents.entry(id) else {
            if export.is_some() {
                let close = close_object(id);
                let _closed_with_the_session_if_not_now =
                    session.as_session().call(GEM_CLOSE, close.as_bytes(), &[]);
            }
            return Err(Failure::ImportDiverged { object: id });
        };
        let resident = vacant.insert(resident);
        self.synced += usize::from(resident.synced().is_some());
        Ok(id)
    }
}
