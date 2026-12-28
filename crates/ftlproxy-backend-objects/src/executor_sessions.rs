// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex};

use ftlproxy_backend_region::SessionIds;
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{Errno, SessionId};

/// The executor session of each open session of a device, by the id that the guest knows, for the
/// calls of one session that name another.
#[derive(Debug, Default)]
pub struct ExecutorSessions(Mutex<HashMap<SessionId, SessionId>>);

impl ExecutorSessions {
    /// Lists the session `ids` until the listing goes.
    ///
    /// # Errors
    ///
    /// Fails with `EEXIST` for a session of the device that is listed already.
    pub fn list(self: &Arc<Self>, ids: SessionIds) -> Result<Listed, Errno> {
        let mut sessions = lock(&self.0);
        let Entry::Vacant(slot) = sessions.entry(ids.device) else {
            return Err(Errno::EEXIST);
        };
        let executor = *slot.insert(ids.executor);
        Ok(Listed {
            sessions: self.clone(),
            ids: SessionIds {
                device: ids.device,
                executor,
            },
        })
    }

    fn executor(&self, device: SessionId) -> Option<SessionId> {
        lock(&self.0).get(&device).copied()
    }
}

/// An open session of a device on the list of its executor sessions.
#[derive(Debug)]
pub struct Listed {
    sessions: Arc<ExecutorSessions>,
    ids: SessionIds,
}

impl Listed {
    /// The executor session of the open session `device` of the same device.
    pub(crate) fn executor(&self, device: SessionId) -> Option<SessionId> {
        self.sessions.executor(device)
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        let removed = lock(&self.sessions.0).remove(&self.ids.device);
        debug_assert_eq!(
            removed,
            Some(self.ids.executor),
            "listed session was removed while its handle remained alive"
        );
    }
}
