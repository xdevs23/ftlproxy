// SPDX-License-Identifier: GPL-3.0-only

use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use ftlproxy_backend_objects::{Bind, Objects, ObjectsConfig};
use ftlproxy_backend_region::{Region, SessionIds};
use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::{Events, Executor, Session as _};
use ftlproxy_log::Log;
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Residency;
use ftlproxy_wire::{Errno, Identity, Reply, Request, RequestId, SessionId};
use virtio_queue::QueueOwnedT;
use vm_memory::{GuestMemoryAtomic, GuestMemoryMmap};

use crate::DeviceExecutor;
use crate::delivery::{Outgoing, Rings, SessionQueues};
use crate::hello::{Answer, HelloReplies};
use crate::ring::{Ring, Start};
use crate::session::{Job, Message, SessionGuest, Work, run_session};
use crate::shared::{Chain, Shared};

#[cfg(test)]
mod tests;
mod vhost_user;

pub(crate) struct Device<R, E: DeviceExecutor + ?Sized = dyn Executor> {
    executor: Arc<E>,
    registry: R,
    residency: Arc<dyn Residency>,
    bind: Option<Arc<dyn Bind>>,
    region: Option<Arc<Region>>,
    identity: Identity<Vec<u8>>,
    hello: Arc<dyn HelloReplies>,
    pub(crate) shared: Arc<Shared>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resumption {
    Continue,
    Reset,
}

impl<R, E> Device<R, E>
where
    R: HostVendor,
    E: DeviceExecutor + ?Sized + 'static,
{
    pub(crate) fn new(
        executor: Arc<E>,
        registry: R,
        objects: ObjectsConfig,
        region: Option<Arc<Region>>,
        identity: Identity<Vec<u8>>,
        hello: Arc<dyn HelloReplies>,
        log: Arc<Log>,
    ) -> Device<R, E> {
        Device {
            executor,
            registry,
            residency: objects.residency,
            bind: objects.bind,
            region,
            identity,
            hello,
            shared: Arc::new(Shared {
                sessions: Mutex::default(),
                memory: Mutex::new(GuestMemoryAtomic::new(GuestMemoryMmap::new())),
                ram: Mutex::new(GuestMemoryAtomic::new(GuestMemoryMmap::new())),
                pending: Mutex::default(),
                waiting_replies: Mutex::default(),
                waiting_answers: Mutex::default(),
                started: Condvar::new(),
                generation: AtomicU64::new(0),
                held: Mutex::default(),
                confirmed: Condvar::new(),
                log,
            }),
        }
    }

    fn requests(&self, rings: &Rings) -> io::Result<()> {
        loop {
            let memory = self.shared.memory();
            let Some(mut requests) = rings.requests.running() else {
                return Ok(());
            };
            requests.disable_notification().map_err(io::Error::other)?;
            let mut generation = self.shared.generation();
            let chains: Vec<Chain> = requests
                .get_queue_mut()
                .iter(memory)
                .map_err(io::Error::other)?
                .collect();
            if chains.is_empty() && !requests.enable_notification().map_err(io::Error::other)? {
                return Ok(());
            }
            drop(requests);
            for chain in chains {
                generation = self.request(generation, chain, rings);
            }
        }
    }

    fn request(&self, generation: u64, chain: Chain, rings: &Rings) -> u64 {
        let mut frame = Vec::new();
        let read = chain
            .clone()
            .reader(chain.memory())
            .map_err(io::Error::other)
            .and_then(|mut reader| reader.read_to_end(&mut frame));
        let decoded = read.ok().and_then(|_| Request::decode(&mut frame).ok());
        let Some((id, request)) = decoded else {
            rings.complete::<&[u8]>(generation, chain, RequestId(0), Err(Errno::EINVAL));
            return generation;
        };
        let (session, job) = match request {
            Request::Hello { .. } => return self.hello(generation, chain, id, rings),
            Request::OpenSession => {
                let opened = self.open(generation, rings);
                let reply = opened.map(|session| Reply::SessionOpened { session });
                rings.complete::<&[u8]>(generation, chain, id, reply);
                return generation;
            }
            Request::CloseSession { session } => (session, Job::Close),
            Request::Call(call) => (
                call.session,
                Job::Call {
                    nr: call.nr,
                    args: call.args.to_vec(),
                    segments: call.segments.to_vec(),
                    pages: call.pages.to_vec(),
                },
            ),
            Request::MapRegion(object) => (object.session, Job::Map(object.object)),
            Request::Watch { session, watch } => (session, Job::Watch(watch)),
            Request::WatchQueue { session, watch } => (session, Job::WatchQueue(watch)),
            Request::CancelWatch { session, watch } => (session, Job::CancelWatch(watch)),
            Request::ReleaseAck(object) => {
                let acked = self.region.as_ref().map(|region| region.acked(object));
                let reply = acked.map(|()| Reply::Released).ok_or(Errno::ENODEV);
                rings.complete::<&[u8]>(generation, chain, id, reply);
                return generation;
            }
            Request::ReleaseRegion => return self.release_region(generation, chain, id, rings),
            Request::HoldAck(session) => {
                self.shared.confirm(session);
                rings.complete::<&[u8]>(generation, chain, id, Ok(Reply::Held));
                return generation;
            }
        };
        let work = Work {
            generation,
            id,
            chain,
            job,
        };
        self.queue(session, work, rings);
        generation
    }

    fn hello(&self, generation: u64, chain: Chain, id: RequestId, rings: &Rings) -> u64 {
        let mut waiting = lock(&self.shared.waiting_replies);
        if generation != self.shared.generation() {
            return generation;
        }
        let ended = !lock(&self.shared.sessions).open.is_empty();
        let generation = if ended {
            self.restart(&mut waiting)
        } else {
            generation
        };
        drop(waiting);
        let identity = self.identity.clone();
        self.hello
            .pass(Answer::new(generation, chain, id, identity, rings));
        generation
    }

    fn release_region(&self, generation: u64, chain: Chain, id: RequestId, rings: &Rings) -> u64 {
        let Some(region) = self.region.clone() else {
            rings.complete::<&[u8]>(generation, chain, id, Err(Errno::ENODEV));
            return generation;
        };
        let mut waiting = lock(&self.shared.waiting_replies);
        if generation != self.shared.generation() {
            return generation;
        }
        let generation = self.restart(&mut waiting);
        drop(waiting);
        let queues = SessionQueues {
            rings: rings.clone(),
            generation,
        };
        let replied = chain.clone();
        let removal = move || {
            let removed = region.remove_all(generation, &queues);
            let released = removed.map(|()| Reply::<&[u8]>::Released);
            queues.rings.complete(generation, replied, id, released);
        };
        match thread::Builder::new()
            .name("region release".into())
            .spawn(removal)
        {
            Ok(thread) => lock(&self.shared.sessions).threads.push(thread),
            Err(error) => {
                self.shared.report(format_args!(
                    "the thread that empties the region does not start: {error}"
                ));
                rings.complete::<&[u8]>(generation, chain, id, Err(Errno::ENOMEM));
            }
        }
        generation
    }

    fn queue(&self, session: SessionId, work: Work, rings: &Rings) {
        let thread = lock(&self.shared.sessions).open.get(&session).cloned();
        let Some(thread) = thread else {
            let failed = Err(Errno::EINVAL);
            return rings.complete::<&[u8]>(work.generation, work.chain, work.id, failed);
        };
        if let Err(SendError(Message::Work(work))) = thread.send(Message::Work(work)) {
            let _ended_thread = lock(&self.shared.sessions).open.remove(&session);
            rings.lose(work.generation, session);
            let failed = Err(Errno::ECANCELED);
            rings.complete::<&[u8]>(work.generation, work.chain, work.id, failed);
        }
    }

    fn open(&self, generation: u64, rings: &Rings) -> Result<SessionId, Errno> {
        let id = {
            let mut sessions = lock(&self.shared.sessions);
            if generation != self.shared.generation() {
                return Err(Errno::ECANCELED);
            }
            sessions.last = sessions.last.checked_add(1).ok_or(Errno::ENOMEM)?;
            SessionId(sessions.last)
        };
        let (sender, receiver) = mpsc::channel();
        let sender = Arc::new(sender);
        let thread = Arc::downgrade(&sender);
        let events: Events = Arc::new(move |event| {
            if let Some(thread) = thread.upgrade() {
                let _thread_ended = thread.send(Message::Event(event));
            }
        });
        let session = self.executor.open_session(events)?;
        let mut sessions = lock(&self.shared.sessions);
        if generation != self.shared.generation() {
            return Err(Errno::ECANCELED);
        }
        let rings = rings.clone();
        let executor = session.id();
        let region = self.region.as_ref().map(|region| {
            let queues = SessionQueues {
                rings: rings.clone(),
                generation,
            };
            let ids = SessionIds {
                device: id,
                executor,
            };
            region.session(generation, ids, Box::new(queues))
        });
        let guest = SessionGuest {
            rings: rings.clone(),
            generation,
            session: id,
            executor,
        };
        let objects = Objects::<R, E::Session>::new(
            self.registry,
            self.residency.clone(),
            self.bind.clone(),
            region,
            Box::new(guest),
        );
        let thread = thread::Builder::new()
            .name(format!("session {}", id.0))
            .spawn(move || run_session(id, generation, session, objects, &receiver, &rings))
            .map_err(|_| Errno::ENOMEM)?;
        let _none_for_a_new_id = sessions.open.insert(id, sender);
        let (ended, running) = sessions
            .threads
            .drain(..)
            .partition(JoinHandle::is_finished);
        sessions.threads = running;
        sessions.threads.push(thread);
        drop(sessions);
        join(ended);
        Ok(id)
    }

    fn restart(&self, waiting: &mut MutexGuard<'_, Vec<Outgoing>>) -> u64 {
        let mut sessions = lock(&self.shared.sessions);
        let generation = self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(region) = &self.region {
            region.reset(generation);
        }
        sessions.open.clear();
        drop(sessions);
        lock(&self.shared.pending).clear();
        waiting.clear();
        self.shared.started.notify_all();
        lock(&self.shared.held).clear();
        self.shared.confirmed.notify_all();
        generation
    }

    fn settle_start(&self, rings: &Rings) -> Option<Resumption> {
        let mut waiting = lock(&self.shared.waiting_replies);
        let starts = rings.all().map(Ring::start);
        let resumption = resumption(&starts);
        if let Some(resumption) = resumption {
            if resumption == Resumption::Reset {
                let _read_by_each_request = self.restart(&mut waiting);
            }
            for (queue, start) in rings.all().into_iter().zip(starts) {
                if let Some(stop) = start.stop() {
                    queue.settle(stop);
                }
            }
            rings.send_waiting(&mut waiting);
        }
        self.shared.started.notify_all();
        resumption
    }

    fn pass_waiting_answers(&self, rings: &Rings) {
        let waiting = std::mem::take(&mut *lock(&self.shared.waiting_answers));
        for answer in waiting {
            self.hello.pass(answer.with_rings(rings));
        }
    }

    pub(crate) fn join_sessions(&self) {
        let threads = std::mem::take(&mut lock(&self.shared.sessions).threads);
        join(threads);
    }
}

fn resumption(starts: &[Start]) -> Option<Resumption> {
    let any = |matches: fn(&Start) -> bool| starts.iter().any(matches);
    if any(|start| matches!(start, Start::Moved(_))) {
        Some(Resumption::Reset)
    } else if any(|start| matches!(start, Start::Stopped(_))) {
        None
    } else if any(|start| matches!(start, Start::Continues(_))) {
        Some(Resumption::Continue)
    } else {
        None
    }
}

fn join(threads: Vec<JoinHandle<()>>) {
    for thread in threads {
        let _panicked = thread.join();
    }
}
