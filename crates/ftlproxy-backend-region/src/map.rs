// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_log::{RegionMapOutcome, RegionStep};
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Source;
use ftlproxy_wire::{Errno, SessionId, SessionObject};

use crate::frontend::Sent;
use crate::guarded::Locked;
use crate::map_error::MapError;
use crate::state::{Counts, Holder, Kept, MapStep, Mapping, RetryTicket, State};
use crate::table::SourceId;
use crate::{Queues, Region};

pub(crate) struct Request<'a> {
    pub(crate) generation: u64,
    pub(crate) executor: SessionId,
    pub(crate) holder: Holder,
    pub(crate) writable: bool,
    pub(crate) queues: &'a dyn Queues,
}

#[derive(Clone, Copy)]
struct Claim {
    mapping: Mapping,
    counts: Counts,
}

enum Claimed {
    Mapped(u64),
    Free(Claim),
}

enum Finish {
    Mapped,
    Retry(Attempt),
}

enum RoomAfterRefusal {
    Retry(Attempt),
    Full,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Attempt {
    Initial,
    AfterConcurrentRemoval,
    AfterEviction,
}

struct RetrySlot<'a> {
    region: &'a Region,
    ticket: RetryTicket,
}

impl RetrySlot<'_> {
    fn ticket(&self) -> RetryTicket {
        self.ticket
    }
}

impl Drop for RetrySlot<'_> {
    fn drop(&mut self) {
        let mut state = self.region.state.lock();
        if state.owns_retry(self.ticket) {
            state.change(|state| state.release_retry(self.ticket));
        }
    }
}

impl Region {
    pub(crate) fn map(
        &self,
        generation: u64,
        executor: SessionId,
        object: SessionObject,
        source: &Source,
        queues: &dyn Queues,
    ) -> Result<u64, Errno> {
        let request = Request {
            generation,
            executor,
            holder: Holder::Object(object),
            writable: true,
            queues,
        };
        self.map_for(&request, source)
    }

    pub(crate) fn map_for(&self, request: &Request<'_>, source: &Source) -> Result<u64, Errno> {
        let mapped = self.try_map(request, source);
        mapped.map_err(|error| self.failed(request.executor, request.holder, &error))
    }

    /// The offset and writability of the mapping of `holder`, if the guest maps it already,
    /// without a new mapping of `len` bytes.
    pub(crate) fn kept(
        &self,
        generation: u64,
        executor: SessionId,
        holder: Holder,
        len: u64,
    ) -> Result<Option<(u64, bool)>, Errno> {
        let len = self
            .whole_pages(len)
            .map_err(|error| self.failed(executor, holder, &error))?;
        let state = self.state.lock();
        let found = state
            .ensure_current(generation)
            .map(|()| state.kept(holder, len));
        let kept = found.map_err(MapError::from).and_then(|found| {
            found
                .map(|kept| self.keep(executor, holder, len, kept))
                .transpose()
        });
        kept.map_err(|error| self.failed(executor, holder, &error))
    }

    fn failed(&self, executor: SessionId, holder: Holder, error: &MapError) -> Errno {
        let failed = RegionMapOutcome::Failed {
            errno: error.errno().get(),
            cause: error.into(),
        };
        self.log_step(executor, holder, RegionStep::Map(failed));
        error.errno()
    }

    fn keep(
        &self,
        executor: SessionId,
        holder: Holder,
        len: u64,
        kept: Kept,
    ) -> Result<(u64, bool), MapError> {
        match kept {
            Kept::Same { offset, writable } => {
                let kept = RegionMapOutcome::Kept { offset };
                self.log_step(executor, holder, RegionStep::Map(kept));
                Ok((offset, writable))
            }
            Kept::OtherLength(kept) => Err(MapError::KeptWithOtherLength { len, kept }),
        }
    }

    fn whole_pages(&self, len: u64) -> Result<u64, MapError> {
        len.checked_next_multiple_of(self.page.get())
            .ok_or(MapError::LargerThanRegion {
                len,
                size: self.size,
            })
    }

    fn try_map(&self, request: &Request<'_>, source: &Source) -> Result<u64, MapError> {
        if lock(&self.frontend).is_none() {
            return Err(MapError::NoFrontend);
        }
        let id = match request.holder {
            Holder::Object(_) => {
                let metadata = source.file.metadata().map_err(MapError::Source)?;
                Some(SourceId::of(&metadata, source.offset))
            }
            Holder::File(_) => None,
        };
        let len = self.whole_pages(source.len)?;
        if len > self.size {
            return Err(MapError::LargerThanRegion {
                len,
                size: self.size,
            });
        }
        let mut attempt = Attempt::Initial;
        let mut retry_slot = None;
        loop {
            let ticket = retry_slot.as_ref().map(RetrySlot::ticket);
            let claim = match self.claim(request, id, len, ticket)? {
                Claimed::Mapped(offset) => return Ok(offset),
                Claimed::Free(claim) => claim,
            };
            let sent = self.send(request.queues, |frontend| {
                frontend.map(claim.mapping.offset, len, source, request.writable)
            });
            match self.finish(request, claim, attempt, &mut retry_slot, sent)? {
                Finish::Mapped => return Ok(claim.mapping.offset),
                Finish::Retry(next) => attempt = next,
            }
        }
    }

    fn claim(
        &self,
        request: &Request<'_>,
        id: Option<SourceId>,
        len: u64,
        retry: Option<RetryTicket>,
    ) -> Result<Claimed, MapError> {
        let mut state = self.state.lock();
        loop {
            state.ensure_current(request.generation)?;
            match state.next_map_step(request.holder, id, len, retry) {
                MapStep::RemoveAbandoned(abandoned, mapping) => {
                    state = self.remove(state, abandoned, mapping, request.queues);
                }
                MapStep::Kept(kept) => {
                    let (offset, _) = self.keep(request.executor, request.holder, len, kept)?;
                    return Ok(Claimed::Mapped(offset));
                }
                MapStep::Wait => state = state.wait(),
                MapStep::StillMapped => return Err(MapError::StillMapped),
                MapStep::MakeRoom => {
                    state = self
                        .make_room(state, request.queues)
                        .ok_or(MapError::NoFreeRange { len })?;
                }
                MapStep::Claim(offset) => {
                    let mapping = Mapping::new(offset, len, id, request.executor, request.writable);
                    let counts = state.counts();
                    state.change(|state| state.claim(request.holder, mapping));
                    return Ok(Claimed::Free(Claim { mapping, counts }));
                }
            }
        }
    }

    fn finish<'a>(
        &'a self,
        request: &Request<'_>,
        claim: Claim,
        attempt: Attempt,
        retry_slot: &mut Option<RetrySlot<'a>>,
        sent: Sent,
    ) -> Result<Finish, MapError> {
        let mut state = self.state.lock();
        match sent {
            Sent::Done => {
                state.change(|state| state.complete(request.holder, request.generation))?;
                let added = RegionMapOutcome::Added {
                    offset: claim.mapping.offset,
                    len: claim.mapping.len,
                };
                self.log_step(
                    claim.mapping.executor,
                    request.holder,
                    RegionStep::Map(added),
                );
                Ok(Finish::Mapped)
            }
            Sent::Refused(error) => {
                state.change(|state| state.free_mapping(request.holder));
                state.ensure_current(request.generation)?;
                if attempt == Attempt::AfterEviction {
                    return Err(MapError::Refused {
                        offset: claim.mapping.offset,
                        len: claim.mapping.len,
                        error,
                    });
                }
                match self.make_room_after_refusal(
                    state,
                    request,
                    claim.counts,
                    attempt,
                    retry_slot,
                )? {
                    RoomAfterRefusal::Retry(next) => Ok(Finish::Retry(next)),
                    RoomAfterRefusal::Full => Err(MapError::Refused {
                        offset: claim.mapping.offset,
                        len: claim.mapping.len,
                        error,
                    }),
                }
            }
            Sent::Cancelled => {
                state.change(|state| state.free_mapping(request.holder));
                Err(MapError::Cancelled)
            }
        }
    }

    fn make_room_after_refusal<'a>(
        &'a self,
        mut state: Locked<'a>,
        request: &Request<'_>,
        counts_before: Counts,
        attempt: Attempt,
        retry_slot: &mut Option<RetrySlot<'a>>,
    ) -> Result<RoomAfterRefusal, MapError> {
        if retry_slot.is_none() {
            while state.retry_reserved() {
                state = state.wait();
                state.ensure_current(request.generation)?;
            }
            let ticket = state.change(State::reserve_retry);
            *retry_slot = Some(RetrySlot {
                region: self,
                ticket,
            });
        }
        while state.any_changing() {
            state = state.wait();
            state.ensure_current(request.generation)?;
        }
        if attempt == Attempt::Initial && state.counts().net_removed_since(counts_before) {
            return Ok(RoomAfterRefusal::Retry(Attempt::AfterConcurrentRemoval));
        }
        let removed_before = state.removed();
        loop {
            state.ensure_current(request.generation)?;
            if state.removed() != removed_before {
                return Ok(RoomAfterRefusal::Retry(Attempt::AfterEviction));
            }
            if let Some((abandoned, mapping)) = state.abandoned_mapping() {
                state = self.remove(state, abandoned, mapping, request.queues);
            } else if let Some(next) = self.make_room(state, request.queues) {
                state = next;
            } else {
                return Ok(RoomAfterRefusal::Full);
            }
        }
    }
}

#[cfg(test)]
mod tests;
