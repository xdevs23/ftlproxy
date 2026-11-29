// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;

use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::{CallError, TRANSFER_LEN};
use ftlproxy_log::CompletionStep;
use ftlproxy_residency::{Resident, Synced, WriteBack, written};
use ftlproxy_wire::session::ObjectId;
use vm_memory::GuestMemoryMmap;

use super::guest::Held;
use super::{Failure, Objects, SessionOps};

impl<R: HostVendor, S: SessionOps + ?Sized> Objects<R, S> {
    pub(super) fn write_back(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        mut used: Vec<ObjectId>,
    ) -> Result<(), CallError> {
        used.sort_unstable();
        used.dedup();
        let mut write = WriteBack::new(session.as_session(), TRANSFER_LEN);
        for object in used {
            let Some(synced) = synced_resident(&mut self.residents, object) else {
                continue;
            };
            let put = synced.write_back(memory, object, &mut write);
            self.take_written(&mut write)?;
            put?;
        }
        write.finish()?;
        self.take_written(&mut write)
    }

    fn take_written(&mut self, write: &mut WriteBack) -> Result<(), CallError> {
        write.take_written(|object, at, bytes| {
            if let Some(synced) = synced_resident(&mut self.residents, object) {
                synced.written(at, bytes);
            }
        })
    }

    pub(super) fn read_back(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        changed: Vec<ObjectId>,
    ) -> Result<(), Failure> {
        self.try_read_back(session, memory, changed)
            .map_err(|error| Failure::Completion {
                step: CompletionStep::ReadBack,
                error: Some(error),
            })
    }

    fn try_read_back(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        mut changed: Vec<ObjectId>,
    ) -> Result<(), CallError> {
        changed.sort_unstable();
        changed.dedup();
        let compared: Vec<(ObjectId, u64)> = changed
            .into_iter()
            .filter_map(|object| {
                let synced = synced_resident(&mut self.residents, object)?;
                Some((object, synced.compared_len()))
            })
            .filter(|&(_, len)| len > 0)
            .collect();
        let read = written::read_changed(session.as_session(), &compared, TRANSFER_LEN)?;
        if read.is_empty() {
            return Ok(());
        }
        let _held = Held::new(self.guest.as_ref())?;
        for (object, changed) in read {
            if let Some(synced) = synced_resident(&mut self.residents, object) {
                synced.apply(memory, changed)?;
            }
        }
        Ok(())
    }
}

pub(super) fn synced_resident(
    residents: &mut HashMap<ObjectId, Box<dyn Resident>>,
    object: ObjectId,
) -> Option<&mut dyn Synced> {
    residents.get_mut(&object)?.synced()
}

pub(super) fn synced_objects(
    residents: &mut HashMap<ObjectId, Box<dyn Resident>>,
    synced: usize,
) -> Option<impl FnMut(ObjectId) -> bool> {
    (synced > 0).then_some(move |object| synced_resident(residents, object).is_some())
}
