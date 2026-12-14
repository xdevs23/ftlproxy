// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_log::{RegionMapOutcome, RegionStep};
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Source;
use ftlproxy_wire::{Errno, SessionId, SessionObject};

use crate::frontend::Sent;
use crate::guarded::Locked;
use crate::map_error::MapError;
use crate::state::{Counts, MapStep, Mapping, RetryTicket, State};
use crate::table::SourceId;
use crate::{Queues, Region};

struct Request<'a> {
    generation: u64,
    executor: SessionId,
    object: SessionObject,
    queues: &'a dyn Queues,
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
            object,
            queues,
        };
        let mapped = self.try_map(&request, source);
        mapped.map_err(|error| {
            let failed = RegionMapOutcome::Failed {
                errno: error.errno().get(),
                cause: (&error).into(),
            };
            self.log_step(executor, object, RegionStep::Map(failed));
            error.errno()
        })
    }

    fn try_map(&self, request: &Request<'_>, source: &Source) -> Result<u64, MapError> {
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
        let mut attempt = Attempt::Initial;
        let mut retry_slot = None;
        loop {
            let ticket = retry_slot.as_ref().map(RetrySlot::ticket);
            let claim = match self.claim(request, id, len, ticket)? {
                Claimed::Mapped(offset) => return Ok(offset),
                Claimed::Free(claim) => claim,
            };
            let sent = self.send(request.queues, |frontend| {
                frontend.map(claim.mapping.offset, len, source)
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
        id: SourceId,
        len: u64,
        retry: Option<RetryTicket>,
    ) -> Result<Claimed, MapError> {
        let mut state = self.state.lock();
        loop {
            state.ensure_current(request.generation)?;
            match state.next_map_step(request.object, id, len, retry) {
                MapStep::RemoveAbandoned(abandoned, mapping) => {
                    state = self.remove(state, abandoned, mapping, request.queues);
                }
                MapStep::Kept(offset) => {
                    let kept = RegionMapOutcome::Kept { offset };
                    self.log_step(request.executor, request.object, RegionStep::Map(kept));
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
                    let mapping = Mapping::new(offset, len, id, request.executor);
                    let counts = state.counts();
                    state.change(|state| state.claim(request.object, mapping));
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
                state.change(|state| state.complete(request.object, request.generation))?;
                let added = RegionMapOutcome::Added {
                    offset: claim.mapping.offset,
                    len: claim.mapping.len,
                };
                self.log_step(
                    claim.mapping.executor,
                    request.object,
                    RegionStep::Map(added),
                );
                Ok(Finish::Mapped)
            }
            Sent::Refused(error) => {
                state.change(|state| state.free_mapping(request.object));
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
                state.change(|state| state.free_mapping(request.object));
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
