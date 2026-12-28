// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_residency::Source;
use ftlproxy_wire::session::ObjectId;
use ftlproxy_wire::{Errno, SessionId, SessionObject};

use crate::map::Request as MapRequest;
use crate::state::Holder;
use crate::{Queues, Region};

pub struct SessionRegion {
    region: Arc<Region>,
    generation: u64,
    ids: SessionIds,
    queues: Box<dyn Queues>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionIds {
    pub device: SessionId,
    pub executor: SessionId,
}

impl Region {
    pub fn session(
        self: &Arc<Region>,
        generation: u64,
        ids: SessionIds,
        queues: Box<dyn Queues>,
    ) -> SessionRegion {
        self.state.lock().change(|state| state.serve(ids));
        SessionRegion {
            region: self.clone(),
            generation,
            ids,
            queues,
        }
    }
}

impl SessionRegion {
    /// # Errors
    ///
    /// Fails with the `Errno` that the guest gets.
    pub fn map(&self, object: ObjectId, source: &Source) -> Result<u64, Errno> {
        let object = self.of(object);
        self.region.map(
            self.generation,
            self.ids.executor,
            object,
            source,
            &*self.queues,
        )
    }

    pub fn unmap(&self, object: ObjectId) {
        self.region
            .unmap(self.generation, self.of(object), &*self.queues);
    }

    /// Maps the host file of the session from its start, as the source `source` gives it, until
    /// [`SessionRegion::unmap_file`] or the end of the session, for writes if `writable`.
    ///
    /// # Errors
    ///
    /// Fails with the `Errno` that the guest gets.
    pub fn map_file(&self, source: &Source, writable: bool) -> Result<u64, Errno> {
        let request = MapRequest {
            generation: self.generation,
            executor: self.ids.executor,
            holder: self.file(),
            writable,
            queues: &*self.queues,
        };
        self.region.map_for(&request, source)
    }

    /// The offset and writability of the mapping of the host file of the session, if the guest
    /// maps it already, without a new mapping of its first `len` bytes.
    ///
    /// # Errors
    ///
    /// Fails with `EBUSY` for a mapping of another length, and with `ECANCELED` once the device is
    /// reset meanwhile.
    pub fn kept_file(&self, len: u64) -> Result<Option<(u64, bool)>, Errno> {
        self.region
            .kept(self.generation, self.ids.executor, self.file(), len)
    }

    pub fn unmap_file(&self) {
        self.region
            .unmap(self.generation, self.file(), &*self.queues);
    }

    fn file(&self) -> Holder {
        Holder::File(self.ids.device)
    }

    fn of(&self, object: ObjectId) -> SessionObject {
        SessionObject {
            session: self.ids.device,
            object,
        }
    }
}

impl Drop for SessionRegion {
    fn drop(&mut self) {
        let device = self.ids.device;
        self.region
            .state
            .lock()
            .change(|state| state.stop_serving(device));
    }
}
