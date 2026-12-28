// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::sync::Arc;

use ftlproxy_wire::{SessionId, SessionObject};
use vm_memory::GuestMemoryMmap;

use crate::map_error::Cancelled;
use crate::ranges::FreeRanges;
use crate::table::{SourceId, Table};
use crate::{Reset, SessionIds};

pub(crate) struct State {
    generation: u64,
    device_reset_generation: u64,
    free: FreeRanges,
    huge_page: Option<NonZeroU64>,
    mappings: HashMap<Holder, Mapping>,
    retained: Vec<Retained>,
    sessions: HashMap<SessionId, SessionId>,
    table: Table,
    completed: u64,
    removed: u64,
    retry_reservation: Option<RetryTicket>,
    next_retry_ticket: u64,
}

/// What a mapping of the region maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Holder {
    /// A host object, which the guest maps again on its next fault once it gave the mapping up.
    Object(SessionObject),
    /// The host file of a session, from its start. It maps what the calls of the session prepared
    /// on it, which the guest cannot map again once it gave the mapping up, so the region never
    /// asks for its release. The host files of all sessions on a device share one inode, so its
    /// source has no id to tell it apart.
    File(SessionId),
}

impl From<SessionObject> for Holder {
    fn from(object: SessionObject) -> Holder {
        Holder::Object(object)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RetryTicket(u64);

#[derive(Clone, Copy)]
pub(crate) struct Counts {
    completed: u64,
    removed: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Mapping {
    pub(crate) offset: u64,
    pub(crate) len: u64,
    pub(crate) source: Option<SourceId>,
    phase: Phase,
    pub(crate) executor: SessionId,
    writable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Sending,
    Mapped { age: u64 },
    Asked,
    Abandoned(Reset),
    Removing(Reset),
}

struct Retained {
    offset: u64,
    len: u64,
    source: Option<SourceId>,
}

pub(crate) enum MapStep {
    RemoveAbandoned(Holder, Mapping),
    Kept(Kept),
    Wait,
    StillMapped,
    MakeRoom,
    Claim(u64),
}

#[derive(Clone, Copy)]
pub(crate) enum Kept {
    Same { offset: u64, writable: bool },
    OtherLength(u64),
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

pub(crate) enum RefusedUnmap {
    RangeKept,
    RangeFreed,
}

impl Mapping {
    pub(crate) fn new(
        offset: u64,
        len: u64,
        source: Option<SourceId>,
        executor: SessionId,
        writable: bool,
    ) -> Mapping {
        Mapping {
            offset,
            len,
            source,
            phase: Phase::Sending,
            executor,
            writable,
        }
    }

    fn kept(&self, len: u64) -> Kept {
        if self.len == len {
            Kept::Same {
                offset: self.offset,
                writable: self.writable,
            }
        } else {
            Kept::OtherLength(self.len)
        }
    }

    fn changing(&self) -> bool {
        matches!(self.phase, Phase::Sending | Phase::Removing(_))
    }
}

impl Phase {
    fn mapped_by_guest(self) -> bool {
        matches!(self, Phase::Mapped { .. } | Phase::Asked)
    }

    fn after(self, reset: Reset) -> Phase {
        match (self, reset) {
            (Phase::Mapped { .. } | Phase::Asked, _)
            | (Phase::Abandoned(_), Reset::DeviceReset) => Phase::Abandoned(reset),
            (Phase::Removing(_), Reset::DeviceReset) => Phase::Removing(reset),
            (Phase::Sending, _)
            | (Phase::Abandoned(_) | Phase::Removing(_), Reset::DeviceRunning) => self,
        }
    }
}

impl Counts {
    pub(crate) fn net_removed_since(self, earlier: Counts) -> bool {
        self.removed.saturating_sub(earlier.removed)
            > self.completed.saturating_sub(earlier.completed)
    }
}

impl State {
    pub(crate) fn new(size: u64, huge_page: Option<NonZeroU64>) -> State {
        State {
            generation: 0,
            device_reset_generation: 0,
            free: FreeRanges::new(size),
            huge_page,
            mappings: HashMap::new(),
            retained: Vec::new(),
            sessions: HashMap::new(),
            table: Table::default(),
            completed: 0,
            removed: 0,
            retry_reservation: None,
            next_retry_ticket: 0,
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn counts(&self) -> Counts {
        Counts {
            completed: self.completed,
            removed: self.removed,
        }
    }

    pub(crate) fn removed(&self) -> u64 {
        self.removed
    }

    pub(crate) fn retry_reserved(&self) -> bool {
        self.retry_reservation.is_some()
    }

    pub(crate) fn owns_retry(&self, ticket: RetryTicket) -> bool {
        self.retry_reservation == Some(ticket)
    }

    pub(crate) fn reserve_retry(&mut self) -> RetryTicket {
        assert!(
            self.retry_reservation.is_none(),
            "only one thread reserves a retry slot at a time"
        );
        self.next_retry_ticket += 1;
        let ticket = RetryTicket(self.next_retry_ticket);
        self.retry_reservation = Some(ticket);
        ticket
    }

    pub(crate) fn release_retry(&mut self, ticket: RetryTicket) {
        if self.retry_reservation == Some(ticket) {
            self.retry_reservation = None;
        }
    }

    pub(crate) fn ensure_current(&self, generation: u64) -> Result<(), Cancelled> {
        if self.generation == generation {
            Ok(())
        } else {
            Err(Cancelled)
        }
    }

    pub(crate) fn reset(&mut self, generation: u64, reset: Reset) {
        self.generation = generation;
        self.retry_reservation = None;
        if reset == Reset::DeviceReset {
            self.device_reset_generation = generation;
            for retained in self.retained.drain(..) {
                self.free.release(retained.offset, retained.len);
            }
        }
        for mapping in self.mappings.values_mut() {
            mapping.phase = mapping.phase.after(reset);
        }
    }

    pub(crate) fn serve(&mut self, ids: SessionIds) {
        let _device_gives_each_session_a_new_id = self.sessions.insert(ids.device, ids.executor);
    }

    pub(crate) fn stop_serving(&mut self, device: SessionId) {
        let _gone_with_its_session = self.sessions.remove(&device);
    }

    pub(crate) fn mapped_sources(&self) -> HashSet<SourceId> {
        self.sources().collect()
    }

    pub(crate) fn abandoned_mapping(&self) -> Option<(Holder, Mapping)> {
        let mappings = self.mappings.iter();
        let abandoned =
            mappings.filter(|(_, mapping)| matches!(mapping.phase, Phase::Abandoned(_)));
        let (&holder, &mapping) = abandoned.min_by_key(|(holder, _)| **holder)?;
        Some((holder, mapping))
    }

    pub(crate) fn any_changing(&self) -> bool {
        self.mappings.values().any(Mapping::changing)
    }

    pub(crate) fn all_free(&self) -> bool {
        self.free.all_free()
    }

    pub(crate) fn replace_table(&mut self, memory: Arc<GuestMemoryMmap>) {
        self.table = self.table.next(memory);
    }

    pub(crate) fn next_map_step(
        &self,
        holder: Holder,
        source: Option<SourceId>,
        len: u64,
        retry: Option<RetryTicket>,
    ) -> MapStep {
        if self.retry_reservation.is_some() && self.retry_reservation != retry {
            return self.kept(holder, len).map_or(MapStep::Wait, MapStep::Kept);
        }
        if let Some((abandoned, mapping)) = self.abandoned_mapping() {
            return MapStep::RemoveAbandoned(abandoned, mapping);
        }
        if let Some(kept) = self.kept(holder, len) {
            return MapStep::Kept(kept);
        }
        if self.mappings.contains_key(&holder) {
            return MapStep::Wait;
        }
        if let Some(source) = source
            && (self.sources().any(|known| known == source) || self.table.contains(source))
        {
            return MapStep::StillMapped;
        }
        match self.fit(len) {
            Some(offset) => MapStep::Claim(offset),
            None => MapStep::MakeRoom,
        }
    }

    pub(crate) fn kept(&self, holder: Holder, len: u64) -> Option<Kept> {
        let mapping = self.mappings.get(&holder)?;
        mapping.phase.mapped_by_guest().then(|| mapping.kept(len))
    }

    fn fit(&self, len: u64) -> Option<u64> {
        match self.huge_page {
            Some(align) if len >= align.get() => self
                .free
                .first_fit_aligned(len, align)
                .or_else(|| self.free.first_fit(len)),
            _ => self.free.first_fit(len),
        }
    }

    pub(crate) fn claim(&mut self, holder: Holder, mapping: Mapping) {
        self.free.take(mapping.offset, mapping.len);
        let earlier = self.mappings.insert(holder, mapping);
        assert!(
            earlier.is_none(),
            "a new mapping is claimed only for a holder without one"
        );
    }

    pub(crate) fn complete(&mut self, holder: Holder, generation: u64) -> Result<(), Cancelled> {
        let current = self.ensure_current(generation);
        let phase = if current.is_ok() {
            self.completed += 1;
            Phase::Mapped {
                age: self.completed,
            }
        } else {
            Phase::Abandoned(self.abandonment_since(generation))
        };
        let ours = self
            .mappings
            .get_mut(&holder)
            .expect("only the thread that sends a mapping takes it out");
        ours.phase = phase;
        current
    }

    pub(crate) fn next_room_step(&self) -> RoomStep {
        let complete = |mapping: &Mapping| matches!(mapping.phase, Phase::Mapped { .. });
        if !self.mappings.values().all(complete) {
            return RoomStep::Wait;
        }
        let ages = self.mappings.iter().filter_map(|(&holder, mapping)| {
            let (Holder::Object(object), Phase::Mapped { age }) = (holder, mapping.phase) else {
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
            .get_mut(&Holder::Object(object))
            .expect("a release is asked for a mapping");
        let Phase::Mapped { .. } = mapping.phase else {
            panic!("only a complete mapping is asked to be given up");
        };
        mapping.phase = Phase::Asked;
    }

    pub(crate) fn confirm_release(&mut self, object: SessionObject) -> ReleaseConfirmation {
        match self.mappings.get_mut(&Holder::Object(object)) {
            Some(mapping) if mapping.phase == Phase::Asked => {
                mapping.phase = Phase::Abandoned(Reset::DeviceRunning);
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

    pub(crate) fn next_unmap_step(&self, holder: Holder) -> UnmapStep {
        let Some(&mapping) = self.mappings.get(&holder) else {
            return UnmapStep::Done;
        };
        match mapping.phase {
            Phase::Sending | Phase::Removing(_) => UnmapStep::Wait,
            Phase::Mapped { .. } | Phase::Asked | Phase::Abandoned(_) => UnmapStep::Remove(mapping),
        }
    }

    pub(crate) fn start_removal(&mut self, holder: Holder) {
        let mapping = self
            .mappings
            .get_mut(&holder)
            .expect("a removal starts for a mapping");
        mapping.phase = match mapping.phase {
            Phase::Mapped { .. } | Phase::Asked => Phase::Removing(Reset::DeviceRunning),
            Phase::Abandoned(reset) => Phase::Removing(reset),
            Phase::Sending | Phase::Removing(_) => {
                panic!("a mapping that a thread sends or removes is not removed")
            }
        };
    }

    pub(crate) fn cancel_removal(&mut self, holder: Holder) {
        let mapping = self
            .mappings
            .get_mut(&holder)
            .expect("only the thread that removes a mapping takes it out");
        let Phase::Removing(reset) = mapping.phase else {
            panic!("only a removal that a thread sends is cancelled");
        };
        mapping.phase = Phase::Abandoned(reset);
    }

    pub(crate) fn refuse_unmap(&mut self, holder: Holder) -> RefusedUnmap {
        let mapping = self
            .mappings
            .remove(&holder)
            .expect("only the thread that removes a mapping takes it out");
        let dropped_at_reset = mapping.phase == Phase::Removing(Reset::DeviceReset);
        let in_table = mapping
            .source
            .is_some_and(|source| self.table.contains(source));
        if dropped_at_reset && !in_table {
            self.free.release(mapping.offset, mapping.len);
            RefusedUnmap::RangeFreed
        } else {
            self.retained.push(Retained {
                offset: mapping.offset,
                len: mapping.len,
                source: mapping.source,
            });
            RefusedUnmap::RangeKept
        }
    }

    pub(crate) fn free_mapping(&mut self, holder: Holder) {
        let mapping = self
            .mappings
            .remove(&holder)
            .expect("only the thread that sends or removes a mapping takes it out");
        if matches!(mapping.phase, Phase::Removing(_)) {
            self.removed += 1;
        }
        self.free.release(mapping.offset, mapping.len);
    }

    fn sources(&self) -> impl Iterator<Item = SourceId> {
        let mapped = self.mappings.values().filter_map(|mapping| mapping.source);
        let retained = self.retained.iter().filter_map(|retained| retained.source);
        mapped.chain(retained)
    }

    fn abandonment_since(&self, generation: u64) -> Reset {
        if self.device_reset_generation > generation {
            Reset::DeviceReset
        } else {
            Reset::DeviceRunning
        }
    }

    #[cfg(test)]
    pub(crate) fn phase(&self, holder: impl Into<Holder>) -> Option<Phase> {
        self.mappings
            .get(&holder.into())
            .map(|mapping| mapping.phase)
    }

    #[cfg(test)]
    pub(crate) fn free_ranges(&self) -> &std::collections::BTreeMap<u64, u64> {
        self.free.by_offset()
    }
}
