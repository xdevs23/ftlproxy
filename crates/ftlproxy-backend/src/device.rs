// SPDX-License-Identifier: GPL-3.0-only

use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SendError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::{self, JoinHandle};

use ftlproxy_backend_objects::{
    Bind, ExecutorSessions, Objects, ObjectsConfig, ReleaseExport, SessionPeers, Shares,
};
use ftlproxy_backend_region::{Region, Reset, SessionIds};
use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::{Events, Executor, Session as _, SessionGroup};
use ftlproxy_log::Log;
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Residency;
use ftlproxy_wire::session::SessionEvent;
use ftlproxy_wire::{Errno, Event, Identity, Reply, Request, RequestId, SessionFile, SessionId};
use virtio_queue::QueueOwnedT;
use vm_memory::{GuestMemoryAtomic, GuestMemoryMmap};

use crate::DeviceExecutor;
use crate::delivery::{Outgoing, Rings, SessionQueues};
use crate::display::{DisplayExports, DisplayLimits, DisplayRelease};
use crate::hello::{Answer, HelloReplies};
use crate::io_pool::IoPool;
use crate::ring::{Ring, Start};
use crate::session::{
    Job, Message, Release, ReleaseDisplay, SessionGuest, SessionTables, Work, run_session,
};
use crate::shared::{Chain, Shared};

#[cfg(test)]
mod tests;
mod vhost_user;

pub(crate) struct DeviceConfig {
    pub(crate) region: Option<Arc<Region>>,
    pub(crate) identity: Identity<Vec<u8>>,
    pub(crate) hello: Arc<dyn HelloReplies>,
    pub(crate) display_enabled: bool,
    pub(crate) display_limits: DisplayLimits,
}

pub(crate) struct Device<R, E: DeviceExecutor + ?Sized = dyn Executor> {
    executor: Arc<E>,
    group: SessionGroup,
    registry: R,
    residency: Arc<dyn Residency>,
    bind: Option<Arc<dyn Bind>>,
    region: Option<Arc<Region>>,
    identity: Identity<Vec<u8>>,
    hello: Arc<dyn HelloReplies>,
    release: ReleaseExport,
    shares: Mutex<Arc<Shares>>,
    executor_sessions: Mutex<Arc<ExecutorSessions>>,
    display_enabled: bool,
    display_release: DisplayRelease,
    display_limits: DisplayLimits,
    display: Arc<Mutex<Arc<DisplayExports>>>,
    io_pool: Arc<IoPool>,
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
        config: DeviceConfig,
        log: Arc<Log>,
    ) -> Device<R, E> {
        let release: ReleaseExport = {
            let executor = executor.clone();
            Arc::new(move |export| {
                let _outcome_logged_by_the_executor = executor.release_export(export);
            })
        };
        let display_release = DisplayRelease {
            export: release.clone(),
            timeline: {
                let executor = executor.clone();
                Arc::new(move |timeline| {
                    if let Some(files) = executor.display_files() {
                        files.release_timeline(timeline);
                    }
                })
            },
        };
        let display = Arc::new(DisplayExports::new(
            display_release.clone(),
            config.display_limits,
        ));
        let shared = Arc::new(Shared {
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
        });
        Device {
            group: SessionGroup::distinct(),
            shares: Mutex::new(Arc::new(Shares::new(release.clone()))),
            executor_sessions: Mutex::default(),
            release,
            display_enabled: config.display_enabled,
            display_release,
            display_limits: config.display_limits,
            display: Arc::new(Mutex::new(display)),
            io_pool: IoPool::new(shared.clone()),
            executor,
            registry,
            residency: objects.residency,
            bind: objects.bind,
            region: config.region,
            identity: config.identity,
            hello: config.hello,
            shared,
        }
    }

    pub(crate) fn executor(&self) -> Arc<E> {
        self.executor.clone()
    }

    pub(crate) fn display(&self) -> Arc<Mutex<Arc<DisplayExports>>> {
        self.display.clone()
    }

    #[cfg(test)]
    pub(crate) fn current_display(&self) -> Arc<DisplayExports> {
        lock(&self.display).clone()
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
            Request::OpenSession { file } => {
                let opened = self.open(generation, rings, file);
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
            Request::MapFile { session, len } => (session, Job::MapFile(len)),
            Request::UnmapFile { session } => (session, Job::UnmapFile),
            Request::Watch { session, watch } => (session, Job::Watch(watch)),
            Request::WatchQueue { session, watch } => (session, Job::WatchQueue(watch)),
            Request::WatchFile { session, watch } => (session, Job::WatchFile(watch)),
            Request::CancelWatch { session, watch } => (session, Job::CancelWatch(watch)),
            Request::Export { object, share } => (
                object.session,
                Job::Export {
                    object: object.object,
                    share,
                },
            ),
            Request::Import { session, share } => (session, Job::Import(share)),
            Request::DefaultBindQueue { session, vm } => (session, Job::DefaultBindQueue(vm)),
            Request::ReleaseShare { exporter, share } => {
                let release = Release {
                    generation,
                    id,
                    chain,
                    share,
                };
                self.release_share(exporter, release, rings);
                return generation;
            }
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
            Request::ExportDisplayBuffer { .. }
            | Request::SyncDisplayBuffer { .. }
            | Request::ExportDisplayTimeline { .. }
            | Request::SignalDisplayTimeline { .. }
            | Request::WatchDisplayTimeline { .. }
            | Request::ReleaseDisplay { .. } => {
                self.display_request(generation, chain, id, &request, rings);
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

    fn display_request(
        &self,
        generation: u64,
        chain: Chain,
        id: RequestId,
        request: &Request<&mut [u8]>,
        rings: &Rings,
    ) {
        if !self.display_enabled || self.executor.display_files().is_none() {
            rings.complete::<&[u8]>(generation, chain, id, Err(Errno::EOPNOTSUPP));
            return;
        }
        let (session, job) = match *request {
            Request::ExportDisplayBuffer { object } => {
                (object.session, Job::ExportDisplayBuffer(object.object))
            }
            Request::SyncDisplayBuffer { session, token } => {
                (session, Job::SyncDisplayBuffer(token))
            }
            Request::ExportDisplayTimeline { session } => (session, Job::ExportDisplayTimeline),
            Request::SignalDisplayTimeline {
                session,
                token,
                point,
                after,
            } => {
                let (target, after) = match after {
                    Some((render_session, fence)) => (render_session, Some(fence)),
                    None => (session, None),
                };
                (
                    target,
                    Job::SignalDisplayTimeline {
                        owner: session,
                        token,
                        point,
                        after,
                    },
                )
            }
            Request::WatchDisplayTimeline {
                session,
                token,
                point,
            } => (session, Job::WatchDisplayTimeline { token, point }),
            Request::ReleaseDisplay { session, token } => {
                let release = ReleaseDisplay {
                    generation,
                    id,
                    chain,
                    session,
                    token,
                };
                self.release_display(release, rings);
                return;
            }
            _ => unreachable!("only display requests are routed here"),
        };
        let work = Work {
            generation,
            id,
            chain,
            job,
        };
        self.queue(session, work, rings);
    }

    fn hello(&self, generation: u64, chain: Chain, id: RequestId, rings: &Rings) -> u64 {
        let mut waiting = lock(&self.shared.waiting_replies);
        if generation != self.shared.generation() {
            return generation;
        }
        let ended = !lock(&self.shared.sessions).open.is_empty();
        let restart = ended.then(|| self.restart(&mut waiting, Reset::DeviceRunning));
        drop(waiting);
        let generation = restart.map_or(generation, Restart::finish);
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
        let restart = self.restart(&mut waiting, Reset::DeviceRunning);
        drop(waiting);
        let generation = restart.finish();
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

    fn release_share(&self, exporter: SessionId, release: Release, rings: &Rings) {
        let (thread, shares) = {
            let sessions = lock(&self.shared.sessions);
            if release.generation != self.shared.generation() {
                return;
            }
            let thread = sessions.open.get(&exporter).cloned();
            (thread, lock(&self.shares).clone())
        };
        let Some(thread) = thread else {
            return release.run(&shares, rings);
        };
        if let Err(SendError(Message::ReleaseShare(release))) =
            thread.send(Message::ReleaseShare(release))
        {
            release.run(&shares, rings);
        }
    }

    fn release_display(&self, release: ReleaseDisplay, rings: &Rings) {
        let (thread, display) = {
            let sessions = lock(&self.shared.sessions);
            if release.generation != self.shared.generation() {
                return;
            }
            let thread = sessions.open.get(&release.session).cloned();
            (thread, lock(&self.display).clone())
        };
        let Some(thread) = thread else {
            return release.run(&display, rings);
        };
        if let Err(SendError(Message::ReleaseDisplay(release))) =
            thread.send(Message::ReleaseDisplay(release))
        {
            release.run(&display, rings);
        }
    }

    fn open(&self, generation: u64, rings: &Rings, file: SessionFile) -> Result<SessionId, Errno> {
        let registry = self.registry.on(file).ok_or(Errno::ENODEV)?;
        let (id, display) = {
            let sessions = lock(&self.shared.sessions);
            if generation != self.shared.generation() {
                return Err(Errno::ECANCELED);
            }
            let id = sessions.ids.next().ok_or(Errno::ENOMEM)?;
            (id, lock(&self.display).clone())
        };
        let (sender, receiver) = mpsc::channel();
        let sender = Arc::new(sender);
        let needs_session_events = Arc::new(AtomicBool::new(false));
        let session_open = Arc::new(AtomicBool::new(true));
        let events = session_events(
            id,
            generation,
            Arc::downgrade(&sender),
            rings.clone(),
            display.clone(),
            needs_session_events.clone(),
            session_open.clone(),
        );
        let session = self.executor.open_session(self.group, events, file)?;
        let mut sessions = lock(&self.shared.sessions);
        if generation != self.shared.generation() {
            return Err(Errno::ECANCELED);
        }
        let rings = rings.clone();
        let executor = session.id();
        let ids = SessionIds {
            device: id,
            executor,
        };
        let region = self.region.as_ref().map(|region| {
            let queues = SessionQueues {
                rings: rings.clone(),
                generation,
            };
            region.session(generation, ids, Box::new(queues))
        });
        let guest = SessionGuest {
            rings: rings.clone(),
            generation,
            session: id,
            executor,
        };
        let shares = lock(&self.shares).clone();
        let objects = Objects::<R, E::Session>::new(
            registry,
            self.residency.clone(),
            self.bind.clone(),
            region,
            Box::new(guest),
            SessionPeers {
                shares: shares.clone(),
                listed: lock(&self.executor_sessions).list(ids)?,
            },
            needs_session_events,
        );
        let io_pool = self.io_pool.clone();
        let thread = thread::Builder::new()
            .name(format!("session {}", id.0))
            .spawn(move || {
                let tables = SessionTables {
                    shares: &shares,
                    display,
                    open: session_open,
                    io_pool,
                };
                run_session(id, generation, session, objects, tables, &receiver, &rings);
            })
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

    /// Starts a new generation. The caller finishes the restart once it no longer holds
    /// `waiting`, since releasing the exports of the ended shares can wait on the executor.
    fn restart(&self, waiting: &mut MutexGuard<'_, Vec<Outgoing>>, reset: Reset) -> Restart {
        let mut sessions = lock(&self.shared.sessions);
        let generation = self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(region) = &self.region {
            region.reset(generation, reset);
        }
        sessions.open.clear();
        let fresh = Arc::new(Shares::new(self.release.clone()));
        let ended = std::mem::replace(&mut *lock(&self.shares), fresh);
        *lock(&self.executor_sessions) = Arc::default();
        let fresh_display = Arc::new(DisplayExports::new(
            self.display_release.clone(),
            self.display_limits,
        ));
        let ended_display = std::mem::replace(&mut *lock(&self.display), fresh_display);
        drop(sessions);
        self.io_pool.cancel_before(generation);
        lock(&self.shared.pending).clear();
        waiting.clear();
        self.shared.started.notify_all();
        lock(&self.shared.held).clear();
        self.shared.confirmed.notify_all();
        Restart {
            generation,
            ended,
            ended_display,
        }
    }

    fn settle_start(&self, rings: &Rings) -> Option<Resumption> {
        let mut waiting = lock(&self.shared.waiting_replies);
        let starts = rings.all().map(Ring::start);
        let resumption = resumption(&starts);
        let mut restart = None;
        if let Some(resumption) = resumption {
            if resumption == Resumption::Reset {
                restart = Some(self.restart(&mut waiting, Reset::DeviceReset));
            }
            for (queue, start) in rings.all().into_iter().zip(starts) {
                if let Some(stop) = start.stop() {
                    queue.settle(stop);
                }
            }
            rings.send_waiting(&mut waiting);
        }
        self.shared.started.notify_all();
        drop(waiting);
        if let Some(restart) = restart {
            let _read_by_each_request = restart.finish();
        }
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
        self.io_pool.shutdown();
    }
}

impl<R, E: DeviceExecutor + ?Sized> Drop for Device<R, E> {
    fn drop(&mut self) {
        self.io_pool.shutdown();
    }
}

/// A generation that started while the shares and display exports of the one before it still hold
/// their executor resources.
#[must_use]
struct Restart {
    generation: u64,
    ended: Arc<Shares>,
    ended_display: Arc<DisplayExports>,
}

impl Restart {
    /// Releases the shares and display exports of the ended generation, and gives the new
    /// generation.
    fn finish(self) -> u64 {
        self.ended.close();
        self.ended_display.close();
        self.generation
    }
}

fn session_events(
    id: SessionId,
    generation: u64,
    thread: Weak<Sender<Message>>,
    rings: Rings,
    display: Arc<DisplayExports>,
    needs_session_events: Arc<AtomicBool>,
    session_open: Arc<AtomicBool>,
) -> Events {
    Arc::new(move |event| match event {
        SessionEvent::FenceSignalled(fence) if !needs_session_events.load(Ordering::Acquire) => {
            if session_open.load(Ordering::Acquire) && thread.upgrade().is_some() {
                let event = Event::FenceSignalled { session: id, fence };
                rings.shared.post(Some(&event), generation, &rings.events);
            }
        }
        SessionEvent::QueueBanned(queue) => {
            if session_open.load(Ordering::Acquire) && thread.upgrade().is_some() {
                let event = Event::QueueBanned { session: id, queue };
                rings.shared.post(Some(&event), generation, &rings.events);
            }
        }
        SessionEvent::TimelineSignalled { timeline, point } => {
            if session_open.load(Ordering::Acquire)
                && thread.upgrade().is_some()
                && generation == rings.shared.generation()
                && let Some((session, token)) = display.complete_timeline_watch(timeline, point)
            {
                let event = Event::DisplayTimelineSignalled {
                    session,
                    token,
                    point,
                };
                rings.shared.post(Some(&event), generation, &rings.events);
            }
        }
        event => {
            if let Some(thread) = thread.upgrade() {
                let _thread_ended = thread.send(Message::Event(event));
            }
        }
    })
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
