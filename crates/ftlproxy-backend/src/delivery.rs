// SPDX-License-Identifier: GPL-3.0-only

use std::io::{self, Write};
use std::sync::{Arc, MutexGuard, PoisonError};

use ftlproxy_backend_region::{Queues, Run};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::EXECUTED_HEAD_LEN;
use ftlproxy_wire::{
    Errno, Event, HEADER_LEN, Loss, Queue, Reply, RequestId, SessionId, SessionObject,
    max_called_segments,
};
use vhost_user_backend::VringState;
use virtio_queue::QueueT;
use vm_memory::{GuestMemoryAtomic, GuestMemoryMmap};

use crate::ring::Ring;
use crate::shared::{Chain, Shared};

#[derive(Clone)]
pub(crate) struct Rings {
    pub(crate) requests: Ring,
    pub(crate) events: Ring,
    pub(crate) shared: Arc<Shared>,
}

pub(crate) struct SessionQueues {
    pub(crate) rings: Rings,
    pub(crate) generation: u64,
}

impl Rings {
    pub(crate) fn new(vrings: &[Ring], shared: &Arc<Shared>) -> Rings {
        let ring = |queue: Queue| vrings[usize::from(queue.index())].clone();
        Rings {
            requests: ring(Queue::Requests),
            events: ring(Queue::Events),
            shared: shared.clone(),
        }
    }

    pub(crate) fn all(&self) -> [&Ring; Queue::ALL.len()] {
        Queue::ALL.map(|queue| match queue {
            Queue::Requests => &self.requests,
            Queue::Events => &self.events,
        })
    }

    pub(crate) fn complete<B: AsRef<[u8]>>(
        &self,
        generation: u64,
        chain: Chain,
        id: RequestId,
        reply: Result<Reply<B>, Errno>,
    ) {
        let (reply, _) = self.shared.outgoing(generation, chain, id, reply);
        self.deliver_or_wait(reply);
    }

    fn deliver_or_wait(&self, reply: Outgoing) {
        let mut waiting = lock(&self.shared.waiting_replies);
        if let Err(reply) = self.deliver(&waiting, reply) {
            waiting.push(reply);
        }
    }

    pub(crate) fn deliver(
        &self,
        _waiting: &MutexGuard<'_, Vec<Outgoing>>,
        reply: Outgoing,
    ) -> Result<bool, Outgoing> {
        if reply.generation != self.shared.generation() {
            return Ok(false);
        }
        let Some(mut requests) = self.requests.running() else {
            return Err(reply);
        };
        let returned = self.shared.put(&mut requests, reply);
        if returned && let Err(error) = requests.signal_used_queue() {
            self.shared.report(error);
        }
        Ok(returned)
    }

    pub(crate) fn send_waiting(&self, waiting: &mut MutexGuard<'_, Vec<Outgoing>>) {
        if waiting.is_empty() {
            return;
        }
        let Some(mut requests) = self.requests.running() else {
            return;
        };
        let mut returned = false;
        for reply in waiting.drain(..) {
            returned |= self.shared.put(&mut requests, reply);
        }
        if returned && let Err(error) = requests.signal_used_queue() {
            self.shared.report(error);
        }
    }

    fn wait_running(&self, generation: u64) -> Result<Run, Errno> {
        let mut waiting = lock(&self.shared.waiting_replies);
        while generation == self.shared.generation() {
            let stops: Option<u64> = self.all().map(Ring::stops_if_started).into_iter().sum();
            if let Some(stops) = stops {
                return Ok(Run(stops));
            }
            waiting = self
                .shared
                .started
                .wait(waiting)
                .unwrap_or_else(PoisonError::into_inner);
        }
        Err(Errno::ECANCELED)
    }

    fn release(&self, generation: u64, object: SessionObject) {
        let event = Event::Release(object);
        self.shared.post(Some(&event), generation, &self.events);
    }

    pub(crate) fn lose(&self, generation: u64, session: SessionId) {
        let event = Event::Lost(Loss::Session {
            session,
            reason: Errno::ECANCELED,
        });
        self.shared.post(Some(&event), generation, &self.events);
    }
}

impl Queues for SessionQueues {
    fn release(&self, object: SessionObject) {
        self.rings.release(self.generation, object);
    }

    fn wait_running(&self) -> Result<Run, Errno> {
        self.rings.wait_running(self.generation)
    }
}

pub(crate) struct Outgoing {
    generation: u64,
    chain: Chain,
    frame: Option<Vec<u8>>,
}

fn encode<B: AsRef<[u8]>>(id: RequestId, reply: Result<Reply<B>, Errno>) -> Vec<u8> {
    let mut frame = Vec::new();
    let encoded = match reply {
        Ok(reply) => reply.encode(id, &mut frame),
        Err(errno) => Reply::<&[u8]>::Failed(errno).encode(id, &mut frame),
    };
    if encoded.is_err() {
        frame.clear();
        let _fits = Reply::<&[u8]>::Failed(Errno::EIO).encode(id, &mut frame);
    }
    frame
}

#[derive(Clone, Copy)]
pub(crate) enum CallBudget {
    Segments(u32),
    TooShort { needed: u32 },
    Refused(Errno),
}

pub(crate) fn reply_room(chain: &Chain) -> io::Result<usize> {
    Ok(chain
        .clone()
        .writer(chain.memory())
        .map_err(io::Error::other)?
        .available_bytes())
}

pub(crate) fn call_segment_budget(chain: &Chain, args_len: usize) -> io::Result<CallBudget> {
    let room = reply_room(chain)?;
    let Some(wire_max) = max_called_segments(args_len) else {
        return Ok(CallBudget::Refused(Errno::EINVAL));
    };
    let Some(min_reply) = HEADER_LEN
        .checked_add(EXECUTED_HEAD_LEN)
        .and_then(|head| head.checked_add(args_len))
    else {
        return Ok(CallBudget::Refused(Errno::EINVAL));
    };
    let Some(room_segments) = room.checked_sub(min_reply) else {
        return Ok(match u32::try_from(min_reply) {
            Ok(needed) => CallBudget::TooShort { needed },
            Err(_) => CallBudget::Refused(Errno::EINVAL),
        });
    };
    let budget = u32::try_from(room_segments)
        .unwrap_or(u32::MAX)
        .min(wire_max);
    Ok(CallBudget::Segments(budget))
}

fn fit<B: AsRef<[u8]>>(
    chain: &Chain,
    id: RequestId,
    reply: Result<Reply<B>, Errno>,
) -> io::Result<(Vec<u8>, bool)> {
    let room = reply_room(chain)?;
    let frame = encode(id, reply);
    if frame.len() <= room {
        return Ok((frame, true));
    }
    let needed = u32::try_from(frame.len()).map_err(io::Error::other)?;
    Ok((encode::<&[u8]>(id, Ok(Reply::TooShort { needed })), false))
}

impl Shared {
    pub(crate) fn outgoing<B: AsRef<[u8]>>(
        &self,
        generation: u64,
        chain: Chain,
        id: RequestId,
        reply: Result<Reply<B>, Errno>,
    ) -> (Outgoing, bool) {
        let (frame, whole) = match fit(&chain, id, reply) {
            Ok((frame, whole)) => (Some(frame), whole),
            Err(error) => {
                self.report(error);
                (None, false)
            }
        };
        let reply = Outgoing {
            generation,
            chain,
            frame,
        };
        (reply, whole)
    }

    pub(crate) fn put(
        &self,
        requests: &mut VringState<GuestMemoryAtomic<GuestMemoryMmap>>,
        reply: Outgoing,
    ) -> bool {
        let Outgoing { chain, frame, .. } = reply;
        let head = chain.head_index();
        let memory = chain.memory().clone();
        let written = frame.map_or(Ok(0), |frame| {
            let mut writer = chain.writer(&memory).map_err(io::Error::other)?;
            writer.write_all(&frame)?;
            u32::try_from(frame.len()).map_err(io::Error::other)
        });
        let len = written.unwrap_or_else(|error| {
            self.report(error);
            0
        });
        if let Err(error) = requests.add_used(head, len) {
            self.report(error);
            return false;
        }
        true
    }

    pub(crate) fn post(&self, event: Option<&Event>, generation: u64, queue: &Ring) {
        let memory = self.memory();
        let mut pending = lock(&self.pending);
        if generation != self.generation() {
            return;
        }
        if let Some(event) = event {
            let mut frame = Vec::new();
            match event.encode(&mut frame) {
                Ok(()) => pending.push_back(frame),
                Err(error) => self.report(format!("{error:?}")),
            }
        }
        let Some(mut queue) = queue.running() else {
            return;
        };
        let mut delivered = false;
        while let Some(frame) = pending.front() {
            let Some(chain) = queue.get_queue_mut().pop_descriptor_chain(&*memory) else {
                break;
            };
            let head = chain.head_index();
            let written = chain
                .writer(&*memory)
                .map_err(io::Error::other)
                .and_then(|mut writer| writer.write_all(frame))
                .and_then(|()| u32::try_from(frame.len()).map_err(io::Error::other));
            let len = match written {
                Ok(len) => {
                    let _delivered = pending.pop_front();
                    len
                }
                Err(error) => {
                    self.report(error);
                    0
                }
            };
            if let Err(error) = queue.add_used(head, len) {
                self.report(error);
            }
            delivered = true;
        }
        if delivered && let Err(error) = queue.signal_used_queue() {
            self.report(error);
        }
    }
}
