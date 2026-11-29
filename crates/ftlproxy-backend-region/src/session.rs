// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_residency::Source;
use ftlproxy_wire::session::ObjectId;
use ftlproxy_wire::{Errno, SessionId, SessionObject};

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
    pub fn map(&self, object: ObjectId, source: &Source<'_>) -> Result<u64, Errno> {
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
