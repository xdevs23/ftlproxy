// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_log::{RegionMapOutcome, RegionStep};
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Source;
use ftlproxy_wire::{Errno, SessionId, SessionObject};

use crate::frontend::Sent;
use crate::map_error::MapError;
use crate::state::{MapStep, Mapping};
use crate::table::SourceId;
use crate::{MaxMemRegionsError, Queues, Region};

// MAX_MEM_SLOTS of vhost-user-backend 0.23.0 (src/handler.rs, read 2026-10-21). QEMU 11.1 aborts
// once a memory table grows past 512 entries (hw/virtio/vhost-user.c,
// vhost_user_add_remove_regions) and a fix for it is only posted (qemu-devel, 2026-08), so the
// region counts the slots itself.
pub(crate) const SLOTS: usize = 509;

enum Claimed {
    Mapped(u64),
    Free(Mapping),
}

impl Region {
    pub(crate) fn map(
        &self,
        generation: u64,
        executor: SessionId,
        object: SessionObject,
        source: &Source<'_>,
        queues: &dyn Queues,
    ) -> Result<u64, Errno> {
        let mapped = self.try_map(generation, executor, object, source, queues);
        mapped.map_err(|error| {
            let failed = RegionMapOutcome::Failed {
                errno: error.errno().get(),
                cause: (&error).into(),
            };
            self.log_step(executor, object, RegionStep::Map(failed));
            error.errno()
        })
    }

    fn try_map(
        &self,
        generation: u64,
        executor: SessionId,
        object: SessionObject,
        source: &Source<'_>,
        queues: &dyn Queues,
    ) -> Result<u64, MapError> {
        if lock(&self.frontend).is_none() {
            return Err(MapError::NoFrontend);
        }
        let metadata = source.file.metadata().map_err(MapError::Source)?;
        let id = SourceId::of(&metadata, source.offset);
        let len = source.len.next_multiple_of(self.page.get());
        if len > self.size {
            return Err(MapError::LargerThanRegion {
                len,
                size: self.size,
            });
        }
        match self.claim(generation, executor, object, id, len, queues)? {
            Claimed::Mapped(offset) => Ok(offset),
            Claimed::Free(mapping) => {
                let sent = self.send(queues, |frontend| frontend.map(mapping.offset, len, source));
                self.finish(generation, object, mapping, sent)?;
                Ok(mapping.offset)
            }
        }
    }

    fn slots(&self) -> Result<usize, MaxMemRegionsError> {
        let kernel = self.kernel_vhost.max_mem_regions()?;
        Ok(kernel.map_or(SLOTS, |regions| usize::from(regions).min(SLOTS)))
    }

    fn claim(
        &self,
        generation: u64,
        executor: SessionId,
        object: SessionObject,
        id: SourceId,
        len: u64,
        queues: &dyn Queues,
    ) -> Result<Claimed, MapError> {
        let slots = self.slots().map_err(MapError::KernelLimit)?;
        let mut state = self.state.lock();
        loop {
            state.ensure_current(generation)?;
            match state.next_map_step(object, id, len, slots) {
                MapStep::RemoveAbandoned(abandoned, mapping) => {
                    state = self.remove(state, abandoned, mapping, queues);
                }
                MapStep::Kept(offset) => {
                    let kept = RegionMapOutcome::Kept { offset };
                    self.log_step(executor, object, RegionStep::Map(kept));
                    return Ok(Claimed::Mapped(offset));
                }
                MapStep::Wait => state = state.wait(),
                MapStep::StillMapped => return Err(MapError::StillMapped),
                MapStep::MakeRoom(no_room) => {
                    state = self.make_room(state, queues).ok_or(no_room)?;
                }
                MapStep::Claim(offset) => {
                    let mapping = Mapping::new(offset, len, id, executor);
                    state.change(|state| state.claim(object, mapping));
                    return Ok(Claimed::Free(mapping));
                }
            }
        }
    }

    fn finish(
        &self,
        generation: u64,
        object: SessionObject,
        mapping: Mapping,
        sent: Sent,
    ) -> Result<(), MapError> {
        let mut state = self.state.lock();
        match sent {
            Sent::Done => {}
            Sent::Refused(error) => {
                state.change(|state| state.free_mapping(object));
                return Err(MapError::Refused {
                    offset: mapping.offset,
                    len: mapping.len,
                    error,
                });
            }
            Sent::Cancelled => {
                state.change(|state| state.free_mapping(object));
                return Err(MapError::Cancelled);
            }
        }
        state = state.wait_while(|state| {
            state.generation() == generation && !state.table_maps(mapping.source)
        });
        state.change(|state| state.complete(object, generation))?;
        let added = RegionMapOutcome::Added {
            offset: mapping.offset,
            len: mapping.len,
        };
        self.log_step(mapping.executor, object, RegionStep::Map(added));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
