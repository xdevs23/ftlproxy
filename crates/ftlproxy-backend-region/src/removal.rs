// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_causes::causes;
use ftlproxy_log::{RangeAfterRefusal, RegionStep, RegionUnmapOutcome, ReleaseAckOutcome};
use ftlproxy_wire::{Errno, SessionObject};

use crate::frontend::Sent;
use crate::guarded::Locked;
use crate::state::{Mapping, RefusedUnmap, ReleaseConfirmation, RoomStep, UnmapSent, UnmapStep};
use crate::{Queues, Region};

impl Region {
    pub(crate) fn unmap(&self, generation: u64, object: SessionObject, queues: &dyn Queues) {
        let mut state = self.state.lock();
        while state.generation() == generation {
            match state.next_unmap_step(object) {
                UnmapStep::Done => return,
                UnmapStep::Wait => state = state.wait(),
                UnmapStep::Remove(mapping) => {
                    drop(self.remove(state, object, mapping, queues));
                    return;
                }
            }
        }
    }

    /// # Errors
    ///
    /// Fails with the `Errno` that the guest gets.
    pub fn remove_all(&self, generation: u64, queues: &dyn Queues) -> Result<(), Errno> {
        let mut state = self.state.lock();
        loop {
            state.ensure_current(generation)?;
            if let Some((abandoned, mapping)) = state.abandoned_mapping() {
                state = self.remove(state, abandoned, mapping, queues);
            } else if state.any_changing() {
                state = state.wait();
            } else if state.all_free() {
                return Ok(());
            } else {
                return Err(Errno::EIO);
            }
        }
    }

    pub(crate) fn make_room<'a>(
        &'a self,
        mut state: Locked<'a>,
        queues: &dyn Queues,
    ) -> Option<Locked<'a>> {
        match state.next_room_step() {
            RoomStep::Wait => Some(state.wait()),
            RoomStep::Release { object, executor } => {
                state.change(|state| state.ask_release(object));
                drop(state);
                self.log_step(executor, object, RegionStep::Release);
                queues.release(object);
                Some(self.state.lock())
            }
            RoomStep::Full => None,
        }
    }

    pub fn acked(&self, object: SessionObject) {
        let confirmation = self
            .state
            .lock()
            .change(|state| state.confirm_release(object));
        let (executor, outcome) = match confirmation {
            ReleaseConfirmation::Abandoned { executor } => {
                (Some(executor), ReleaseAckOutcome::Abandoned)
            }
            ReleaseConfirmation::NotAsked { executor } => {
                (Some(executor), ReleaseAckOutcome::NotAsked)
            }
            ReleaseConfirmation::NoMapping { executor } => (executor, ReleaseAckOutcome::NoMapping),
        };
        if let Some(executor) = executor {
            self.log_step(executor, object, RegionStep::ReleaseAck(outcome));
        }
    }

    pub(crate) fn remove<'a>(
        &'a self,
        mut state: Locked<'a>,
        object: SessionObject,
        mapping: Mapping,
        queues: &dyn Queues,
    ) -> Locked<'a> {
        let generation = state.generation();
        state.change(|state| state.start_removal(object));
        drop(state);
        let sent = self.send(queues, |frontend| {
            frontend.unmap(mapping.offset, mapping.len)
        });
        let mut state = self.state.lock();
        let unmap = match sent {
            Sent::Done => {
                self.log_unmap(object, &mapping, RegionUnmapOutcome::Removed);
                UnmapSent::Taken
            }
            Sent::Refused(error) => {
                let range = match state.change(|state| state.refuse_unmap(object)) {
                    RefusedUnmap::RangeKept => RangeAfterRefusal::StillAllocated,
                    RefusedUnmap::RangeFreed => RangeAfterRefusal::DroppedByFrontend,
                };
                let error = causes(&error);
                let refused = RegionUnmapOutcome::Refused { error, range };
                self.log_unmap(object, &mapping, refused);
                return state;
            }
            Sent::Cancelled => UnmapSent::Cancelled,
        };
        state = state.wait_while(|state| {
            state.generation() == generation && state.table_maps(mapping.source)
        });
        state.change(|state| state.finish_removal(object, unmap));
        state
    }

    fn log_unmap(&self, object: SessionObject, mapping: &Mapping, outcome: RegionUnmapOutcome) {
        let unmap = RegionStep::Unmap {
            offset: mapping.offset,
            len: mapping.len,
            outcome,
        };
        self.log_step(mapping.executor, object, unmap);
    }
}

#[cfg(test)]
mod tests;
