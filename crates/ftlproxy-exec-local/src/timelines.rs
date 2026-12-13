// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex};

use ftlproxy_exec_objects::Table;
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::TimelineId;

/// The exported display synchronization timelines of one executor: each stores the host
/// `drm_syncobj` file descriptor until the timeline is released.
#[derive(Default)]
pub struct Timelines(Mutex<State>);

#[derive(Default)]
struct State {
    table: Table<Arc<OwnedFd>>,
    next_watcher: u64,
    watchers: HashMap<u64, Arc<OwnedFd>>,
}

impl Timelines {
    pub(crate) fn insert(&self, syncobj: OwnedFd) -> Result<TimelineId, Errno> {
        let id = lock(&self.0).table.insert(Arc::new(syncobj))?;
        Ok(TimelineId(id))
    }

    pub(crate) fn get(&self, timeline: TimelineId) -> Result<Arc<OwnedFd>, Errno> {
        lock(&self.0).table.get(timeline.get()).cloned()
    }

    pub(crate) fn contains(&self, timeline: TimelineId) -> bool {
        lock(&self.0).table.get(timeline.get()).is_ok()
    }

    pub(crate) fn register_watcher(&self, wake: Arc<OwnedFd>) -> Result<u64, Errno> {
        let mut state = lock(&self.0);
        let id = state.next_watcher.checked_add(1).ok_or(Errno::ENOMEM)?;
        state.next_watcher = id;
        assert!(
            state.watchers.insert(id, wake).is_none(),
            "monotonic watcher id cannot collide"
        );
        Ok(id)
    }

    pub(crate) fn unregister_watcher(&self, watcher_id: u64) {
        drop(lock(&self.0).watchers.remove(&watcher_id));
    }

    /// Duplicates the `drm_syncobj` file descriptor for `timeline`.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for a timeline that the table lacks, or with the OS error if
    /// duplicating the descriptor fails.
    pub fn clone_fd(&self, timeline: TimelineId) -> Result<OwnedFd, Errno> {
        let syncobj = self.get(timeline)?;
        syncobj
            .as_fd()
            .try_clone_to_owned()
            .map_err(|error| ftlproxy_executor::errno(&error))
    }

    /// Removes `timeline` from the table if present and wakes any session watching it so pending
    /// watch descriptors are closed promptly.
    pub fn release(&self, timeline: TimelineId) {
        let wakes: Vec<Arc<OwnedFd>> = {
            let mut state = lock(&self.0);
            if state.table.remove(timeline.get()).is_none() {
                return;
            }
            state.watchers.values().cloned().collect()
        };
        for wake in wakes {
            wake_eventfd(&wake);
        }
    }
}

fn wake_eventfd(fd: &OwnedFd) {
    let increment = 1u64.to_ne_bytes();
    loop {
        match rustix::io::write(fd, &increment) {
            Ok(written) => {
                assert_eq!(written, increment.len());
                return;
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(rustix::io::Errno::AGAIN) => return,
            Err(error) => panic!("eventfd wake failed unexpectedly: {error}"),
        }
    }
}
