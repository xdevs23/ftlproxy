// SPDX-License-Identifier: GPL-3.0-only

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ftlproxy_wire::{SessionId, SessionObject};
use vm_memory::GuestMemoryMmap;

use crate::SessionIds;
use crate::map_error::{Cancelled, NoRoom};
use crate::ranges::FreeRanges;
use crate::table::{SourceId, Table};

pub(crate) struct State {
    generation: u64,
    free: FreeRanges,
    mappings: HashMap<SessionObject, Mapping>,
    sessions: HashMap<SessionId, SessionId>,
    table: Table,
    completed: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Mapping {
    pub(crate) offset: u64,
    pub(crate) len: u64,
    pub(crate) source: SourceId,
    phase: Phase,
    pub(crate) executor: SessionId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Sending,
    Mapped { age: u64 },
    Asked,
    Abandoned,
    Removing,
    Unmapped,
}

pub(crate) enum MapStep {
    RemoveAbandoned(SessionObject, Mapping),
    Kept(u64),
    Wait,
    StillMapped,
    MakeRoom(NoRoom),
    Claim(u64),
}

pub(crate) enum RoomStep {
    Wait,
    Release {
        object: SessionObject,
        executor: SessionId,
    },
    Full,
}

pub(crate) enum UnmapStep {
    Done,
    Wait,
    Remove(Mapping),
}

pub(crate) enum ReleaseConfirmation {
    Abandoned { executor: SessionId },
    NotAsked { executor: SessionId },
    NoMapping { executor: Option<SessionId> },
}

#[derive(Clone, Copy)]
pub(crate) enum UnmapSent {
    Taken,
    Cancelled,
}

pub(crate) enum RefusedUnmap {
    RangeKept,
    RangeFreed,
}

impl Mapping {
    pub(crate) fn new(offset: u64, len: u64, source: SourceId, executor: SessionId) -> Mapping {
        Mapping {
            offset,
            len,
            source,
            phase: Phase::Sending,
            executor,
        }
    }

    fn changing(&self) -> bool {
        matches!(
            self.phase,
            Phase::Sending | Phase::Removing | Phase::Unmapped
        )
    }
}

impl Phase {
    fn mapped_by_guest(self) -> bool {
        matches!(self, Phase::Mapped { .. } | Phase::Asked)
    }
}

impl State {
    pub(crate) fn new(size: u64) -> State {
        State {
            generation: 0,
            free: FreeRanges::new(size),
            mappings: HashMap::new(),
            sessions: HashMap::new(),
            table: Table::default(),
            completed: 0,
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn ensure_current(&self, generation: u64) -> Result<(), Cancelled> {
        if self.generation == generation {
            Ok(())
        } else {
            Err(Cancelled)
        }
    }

    pub(crate) fn reset(&mut self, generation: u64) {
        self.generation = generation;
        for mapping in self.mappings.values_mut() {
            if mapping.phase.mapped_by_guest() {
                mapping.phase = Phase::Abandoned;
            }
        }
    }

    pub(crate) fn serve(&mut self, ids: SessionIds) {
        let _device_gives_each_session_a_new_id = self.sessions.insert(ids.device, ids.executor);
    }

    pub(crate) fn stop_serving(&mut self, device: SessionId) {
        let _gone_with_its_session = self.sessions.remove(&device);
    }

    pub(crate) fn mapped_sources(&self) -> HashSet<SourceId> {
        self.mappings
            .values()
            .map(|mapping| mapping.source)
            .collect()
    }

    pub(crate) fn abandoned_mapping(&self) -> Option<(SessionObject, Mapping)> {
        let mappings = self.mappings.iter();
        let abandoned = mappings.filter(|(_, mapping)| mapping.phase == Phase::Abandoned);
        let (&object, &mapping) = abandoned.min_by_key(|(object, _)| **object)?;
        Some((object, mapping))
    }

    pub(crate) fn any_changing(&self) -> bool {
        self.mappings.values().any(Mapping::changing)
    }

    pub(crate) fn all_free(&self) -> bool {
        self.free.all_free()
    }

    pub(crate) fn table_maps(&self, source: SourceId) -> bool {
        self.table.contains(source)
    }

    pub(crate) fn replace_table(&mut self, memory: Arc<GuestMemoryMmap>) {
        self.table = self.table.next(memory);
        self.free_unmapped();
    }

    pub(crate) fn next_map_step(
        &self,
        object: SessionObject,
        source: SourceId,
        len: u64,
        slots: usize,
    ) -> MapStep {
        if let Some((abandoned, mapping)) = self.abandoned_mapping() {
            return MapStep::RemoveAbandoned(abandoned, mapping);
        }
        match self.mappings.get(&object) {
            Some(mapping) if mapping.phase.mapped_by_guest() => {
                return MapStep::Kept(mapping.offset);
            }
            Some(_) => return MapStep::Wait,
            None => {}
        }
        if self.table.contains(source) {
            return MapStep::StillMapped;
        }
        match self.free_range(len, slots) {
            Ok(offset) => MapStep::Claim(offset),
            Err(no_room) => MapStep::MakeRoom(no_room),
        }
    }

    pub(crate) fn claim(&mut self, object: SessionObject, mapping: Mapping) {
        let Entry::Vacant(slot) = self.mappings.entry(object) else {
            panic!("a new mapping is claimed only for an object without one");
        };
        self.free.take(mapping.offset, mapping.len);
        let _reached_later_by_its_object = slot.insert(mapping);
    }

    pub(crate) fn complete(
        &mut self,
        object: SessionObject,
        generation: u64,
    ) -> Result<(), Cancelled> {
        let current = self.ensure_current(generation);
        let phase = if current.is_ok() {
            self.completed += 1;
            Phase::Mapped {
                age: self.completed,
            }
        } else {
            Phase::Abandoned
        };
        let ours = self
            .mappings
            .get_mut(&object)
            .expect("only the thread that sends a mapping takes it out");
        ours.phase = phase;
        current
    }

    pub(crate) fn next_room_step(&self) -> RoomStep {
        let complete = |mapping: &Mapping| matches!(mapping.phase, Phase::Mapped { .. });
        if !self.mappings.values().all(complete) {
            return RoomStep::Wait;
        }
        let ages = self.mappings.iter().filter_map(|(&object, mapping)| {
            let Phase::Mapped { age } = mapping.phase else {
                return None;
            };
            Some((age, object, mapping.executor))
        });
        match ages.min() {
            Some((_, object, executor)) => RoomStep::Release { object, executor },
            None => RoomStep::Full,
        }
    }

    pub(crate) fn ask_release(&mut self, object: SessionObject) {
        let mapping = self
            .mappings
            .get_mut(&object)
            .expect("a release is asked for a mapping");
        let Phase::Mapped { .. } = mapping.phase else {
            panic!("only a complete mapping is asked to be given up");
        };
        mapping.phase = Phase::Asked;
    }

    pub(crate) fn confirm_release(&mut self, object: SessionObject) -> ReleaseConfirmation {
        match self.mappings.get_mut(&object) {
            Some(mapping) if mapping.phase == Phase::Asked => {
                mapping.phase = Phase::Abandoned;
                ReleaseConfirmation::Abandoned {
                    executor: mapping.executor,
                }
            }
            Some(mapping) => ReleaseConfirmation::NotAsked {
                executor: mapping.executor,
            },
            None => ReleaseConfirmation::NoMapping {
                executor: self.sessions.get(&object.session).copied(),
            },
        }
    }

    pub(crate) fn next_unmap_step(&self, object: SessionObject) -> UnmapStep {
        let Some(&mapping) = self.mappings.get(&object) else {
            return UnmapStep::Done;
        };
        match mapping.phase {
            Phase::Unmapped => UnmapStep::Done,
            Phase::Sending | Phase::Removing => UnmapStep::Wait,
            Phase::Mapped { .. } | Phase::Asked | Phase::Abandoned => UnmapStep::Remove(mapping),
        }
    }

    pub(crate) fn start_removal(&mut self, object: SessionObject) {
        let mapping = self
            .mappings
            .get_mut(&object)
            .expect("a removal starts for a mapping");
        mapping.phase = match mapping.phase {
            Phase::Mapped { .. } | Phase::Asked | Phase::Abandoned => Phase::Removing,
            Phase::Sending | Phase::Removing | Phase::Unmapped => {
                panic!(
                    "a mapping that a thread sends or removes, or that is unmapped, is not removed"
                )
            }
        };
    }

    pub(crate) fn refuse_unmap(&mut self, object: SessionObject) -> RefusedUnmap {
        let mapping = self
            .mappings
            .remove(&object)
            .expect("only the thread that removes a mapping takes it out");
        if self.table.contains(mapping.source) {
            RefusedUnmap::RangeKept
        } else {
            self.free.release(mapping.offset, mapping.len);
            RefusedUnmap::RangeFreed
        }
    }

    pub(crate) fn finish_removal(&mut self, object: SessionObject, sent: UnmapSent) {
        let mapping = self
            .mappings
            .get_mut(&object)
            .expect("only the thread that removes a mapping takes it out");
        if self.table.contains(mapping.source) {
            mapping.phase = match sent {
                UnmapSent::Taken => Phase::Unmapped,
                UnmapSent::Cancelled => Phase::Abandoned,
            };
        } else {
            self.free_mapping(object);
        }
    }

    pub(crate) fn free_mapping(&mut self, object: SessionObject) {
        let mapping = self
            .mappings
            .remove(&object)
            .expect("only the thread that sends or removes a mapping takes it out");
        self.free.release(mapping.offset, mapping.len);
    }

    fn free_range(&self, len: u64, slots: usize) -> Result<u64, NoRoom> {
        let in_flight = self
            .mappings
            .values()
            .filter(|mapping| mapping.phase == Phase::Sending)
            .count();
        let used = self.table.ranges() + in_flight;
        if used >= slots {
            return Err(NoRoom::NoSlot { used, slots });
        }
        self.free.first_fit(len).ok_or(NoRoom::NoFreeRange { len })
    }

    fn free_unmapped(&mut self) {
        let table = &self.table;
        let gone: Vec<Mapping> = self
            .mappings
            .extract_if(|_, mapping| {
                mapping.phase == Phase::Unmapped && !table.contains(mapping.source)
            })
            .map(|(_, mapping)| mapping)
            .collect();
        for mapping in gone {
            self.free.release(mapping.offset, mapping.len);
        }
    }

    #[cfg(test)]
    pub(crate) fn phase(&self, object: SessionObject) -> Option<Phase> {
        self.mappings.get(&object).map(|mapping| mapping.phase)
    }

    #[cfg(test)]
    pub(crate) fn free_ranges(&self) -> &std::collections::BTreeMap<u64, u64> {
        self.free.by_offset()
    }
}
