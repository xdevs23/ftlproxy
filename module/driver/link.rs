// SPDX-License-Identifier: GPL-2.0-only

use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

use ftlproxy_core::walk::Queue as WalkQueue;
use ftlproxy_guest::request::Slot;
use ftlproxy_guest::session::{Liveness, SessionMap, Sessions};
use ftlproxy_guest::share;
use ftlproxy_guest::wait::{List, WatchRecord, WatchState, Watches};
use ftlproxy_guest::Wait;
use ftlproxy_wire::session::{Executed, Fence, QueueId, WatchId};
use ftlproxy_wire::{
    Buffer, Called, DisplayToken, Errno, Event, Loss, OutOfMemory, Reply, Request, RequestId,
    SessionFile, SessionId, SessionObject, ShareId, CANCEL_WATCH_LEN, EVENT_LEN, HOLD_ACK_LEN,
    OBJECT_REQUEST_LEN, REPLY_LEN,
};
use kernel::alloc::KVVec;
use kernel::device::Device;
use kernel::prelude::*;
use kernel::rbtree::{RBTree, RBTreeNode, RBTreeNodeReservation};
use kernel::sync::{Arc, ArcBorrow, CondVar, CondVarTimeoutResult, LockedBy, Mutex, MutexGuard};
use kernel::time::{msecs_to_jiffies, Delta, Jiffies, Msecs};
use kernel::types::Opaque;
use kernel::workqueue::{impl_has_work, new_work, Queue, Work, WorkItem};
use kernel::{new_condvar, new_mutex};

use crate::character::RegisteredFile;
use crate::display_fence::{DisplayWatchRoom, DisplayWatches};
use crate::errno::{errno, error};
use crate::fence::{self, FenceRef, ProxyRoom, Track};
use crate::gem::RegisteredObject;
use crate::queue::{Buffers, Queues};
use crate::region::{Placed, ShmRegion};
use crate::sys;

mod watching;

// An accepted limit of QEMU 11.1.2: its guest gets no signal when the backend disconnects
// (hw/virtio/vhost-user-base.c, hw/virtio/vhost.c, hw/virtio/virtio.c, read 2026-11-25), so only a
// time limit keeps a reboot, an unbind or a module removal from waiting for good. Ending the wait
// for a working backend crashes QEMU at the next start of the device, and a backend that is gone
// fails the assertion on vhost_ops in vhost_dev_start (hw/virtio/vhost.c, read 2026-11-23) there
// whatever the region holds. So the limit lies far above what a working backend needs, and still
// ends a reboot whose backend is gone within a minute.
const RELEASE_LIMIT: Delta = Delta::from_secs(60);

static NEXT_LINK_ID: AtomicU64 = AtomicU64::new(1);

#[pin_data]
pub(crate) struct Link {
    id: u64,
    vdev: NonNull<sys::virtio_device>,
    region: Option<ShmRegion>,
    next_request: AtomicU64,
    next_share: AtomicU64,
    #[pin]
    state: Mutex<State>,
    #[pin]
    room: CondVar,
    #[pin]
    events: CondVar,
    #[pin]
    events_wq: Opaque<sys::wait_queue_head>,
    events_seq: AtomicU64,
    #[pin]
    faults_done: CondVar,
    #[pin]
    resumed: Opaque<sys::wait_queue_head>,
    resumes: AtomicU64,
    #[pin]
    work: Work<Link>,
}

impl_has_work! {
    impl HasWork<Self> for Link { self.work }
}

// SAFETY: the link uses its device only under its lock while it is up, which the device is for.
unsafe impl Send for Link {}

// SAFETY: as for `Send`; the rest of the link is behind its lock or atomic.
unsafe impl Sync for Link {}

struct State {
    queues: Option<Queues<InFlight, EventBuffer>>,
    sessions: Sessions<Tree>,
    closing: KVec<KBox<InFlight>>,
    prepared: usize,
    objects: RBTree<SessionObject, Registered>,
    files: RBTree<SessionId, RegisteredFile>,
    active_faults: usize,
    draining_faults: usize,
    region_released: bool,
    session_queues: RBTree<(SessionId, QueueId), SessionQueue>,
    display_watches: DisplayWatches,
    watches: Watches<WatchList>,
    cancels: RBTree<(SessionId, WatchId), KBox<InFlight>>,
    holds: RBTree<SessionId, Holds>,
    woken: u64,
    ended: u64,
}

enum QueueKind {
    User(WalkQueue),
    VmBind,
}

pub(crate) struct SessionQueue {
    kind: QueueKind,
    track: Track,
    banned: bool,
}

pub(crate) type QueueRoom = RBTreeNodeReservation<(SessionId, QueueId), SessionQueue>;

struct Holds {
    ack: Option<KBox<InFlight>>,
    held: bool,
    owed: bool,
}

pub(crate) struct Registered {
    object: RegisteredObject,
    acks: KVec<KBox<InFlight>>,
    in_flight: usize,
}

#[pin_data]
struct Pending {
    reply: LockedBy<Slot<KVVec<u8>>, State>,
    #[pin]
    replied: Opaque<sys::completion>,
}

// SAFETY: the completion is made for waiters and completers on any thread.
unsafe impl Send for Pending {}

// SAFETY: as for `Send`.
unsafe impl Sync for Pending {}

pub(crate) enum Unanswered {
    Failed(Error),
    Abandoned(Error),
}

#[derive(Clone, Copy)]
enum CallWait {
    Unlimited(Wait),
    Limited(Jiffies),
}

pub(crate) struct Close(KBox<InFlight>);

struct InFlight {
    id: RequestId,
    frame: KVVec<u8>,
    reply: KVVec<u8>,
    pending: Arc<Pending>,
    opens: bool,
    maps: Option<SessionObject>,
    cancels: Option<(SessionId, WatchId)>,
    confirms: Option<SessionId>,
    closes: Option<SessionId>,
    releases_region: bool,
    device_losses: u64,
    held: Option<KBox<dyn Send>>,
}

struct EventBuffer([u8; EVENT_LEN]);

pub(crate) struct Resumed<'a> {
    link: &'a Link,
    state: MutexGuard<'a, State>,
}

pub(crate) struct FaultGuard<'a> {
    link: &'a Link,
}

impl<'a> Resumed<'a> {
    pub(crate) fn begin_fault(mut self) -> FaultGuard<'a> {
        self.state.active_faults += 1;
        let link = self.link;
        drop(self.state);
        FaultGuard { link }
    }
}

impl Drop for FaultGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.link.state.lock();
        state.active_faults -= 1;
        let done = state.active_faults == 0;
        drop(state);
        if done {
            self.link.faults_done.notify_all();
        }
    }
}

pub(crate) struct ReplyFrame {
    id: RequestId,
    frame: KVVec<u8>,
}

struct Tree(RBTree<SessionId, Liveness>);

impl Link {
    /// # Safety
    ///
    /// `vdev` is a valid device.
    pub(crate) unsafe fn new(vdev: NonNull<sys::virtio_device>) -> Result<Arc<Self>> {
        // SAFETY: the caller vouches for the device.
        let region = unsafe { ShmRegion::find(vdev) }?;
        Arc::pin_init(
            pin_init!(Self {
                id: NEXT_LINK_ID.fetch_add(1, Ordering::Relaxed),
                vdev,
                region,
                next_request: AtomicU64::new(1),
                next_share: AtomicU64::new(1),
                state <- new_mutex!(State {
                    queues: None,
                    sessions: Sessions::new(Tree(RBTree::new())),
                    closing: KVec::new(),
                    prepared: 0,
                    objects: RBTree::new(),
                    files: RBTree::new(),
                    active_faults: 0,
                    draining_faults: 0,
                    region_released: false,
                    session_queues: RBTree::new(),
                    display_watches: DisplayWatches::new(),
                    watches: Watches::new(WatchList(KVec::new())),
                    cancels: RBTree::new(),
                    holds: RBTree::new(),
                    woken: 0,
                    ended: fence::context(),
                }),
                room <- new_condvar!(),
                events <- new_condvar!(),
                // SAFETY: the shim initializes the queue it is passed.
                events_wq <- Opaque::ffi_init(|slot| unsafe { sys::ftlproxy_init_wait_queue(slot) }),
                events_seq: AtomicU64::new(0),
                faults_done <- new_condvar!(),
                // SAFETY: the shim initializes the queue it is passed.
                resumed <- Opaque::ffi_init(|slot| unsafe { sys::ftlproxy_init_wait_queue(slot) }),
                resumes: AtomicU64::new(0),
                work <- new_work!("ftlproxy::Link::work"),
            }),
            GFP_KERNEL,
        )
    }

    /// # Safety
    ///
    /// The device is valid, its driver probes it, and the device has the link in its private
    /// pointer, where the interrupt handlers find it.
    pub(crate) unsafe fn up(&self) -> Result {
        let mut state = self.state.lock();
        // SAFETY: the caller vouches for the device, which `down` resets before it goes.
        let queues = state
            .queues
            .insert(unsafe { Queues::find(self.vdev, returned) }?);
        for _ in 0..queues.events.size() {
            let buffer = KBox::new(EventBuffer([0; EVENT_LEN]), GFP_KERNEL)?;
            queues.events.add(buffer).map_err(|(error, _)| error)?;
        }
        queues.ready();
        queues.events.kick();
        Ok(())
    }

    pub(crate) fn down(&self) {
        let mut guard = self.state.lock();
        let queues = guard.queues.take();
        guard.region_released = true;
        self.unmap(&mut guard, None);
        let holds = core::mem::replace(&mut guard.holds, RBTree::new());
        let stored = holds.values().filter(|holds| holds.ack.is_some()).count();
        guard.prepared = guard.prepared.saturating_sub(stored);
        drop(holds);
        self.resume_all();
        if let Some(queues) = queues {
            queues.delete(
                |mut request| {
                    core::mem::forget(request.held.take());
                    self.complete(&mut guard, request, Err(Errno::ECANCELED));
                },
                drop,
            );
            guard.sessions.reset();
            while let Some(mut close) = guard.closing.pop() {
                core::mem::forget(close.held.take());
                self.complete(&mut guard, close, Err(Errno::ECANCELED));
            }
        }
        guard.end(|_| true);
        guard.session_queues = RBTree::new();
        guard.display_watches.cancel_all();
        guard.watches.lose(&Loss::Device);
        guard.woken = guard.woken.wrapping_add(1);
        drop(guard);
        self.room.notify_all();
        self.notify_events();
        // SAFETY: the work is valid as long as the link.
        unsafe { sys::flush_work(Work::raw_get(&self.work)) };
    }

    pub(crate) fn call(
        &self,
        request: &Request<&[u8]>,
        reply_len: usize,
        wait: Wait,
    ) -> Result<ReplyFrame, Unanswered> {
        self.call_within(request, reply_len, CallWait::Unlimited(wait))
    }

    fn call_within(
        &self,
        request: &Request<&[u8]>,
        reply_len: usize,
        mut wait: CallWait,
    ) -> Result<ReplyFrame, Unanswered> {
        let failed = Unanswered::Failed;
        let pending = Pending::new(&self.state, Slot::Waiting).map_err(failed)?;
        let mut request = (self.prepare(request, reply_len, pending.clone())).map_err(failed)?;
        let id = request.id;
        let mut state = self.state.lock();
        while let Err((sent, unsent)) = state.submit(request) {
            if sent != ENOSPC {
                return Err(failed(sent));
            }
            wait = wait.for_room(&self.room, &mut state).map_err(failed)?;
            request = unsent;
        }
        drop(state);
        // SAFETY: the completion is valid while the pending request is, which this call holds.
        let ended = unsafe { wait.for_reply(pending.replied.get()) };
        let mut state = self.state.lock();
        let slot = pending.reply.access_mut(&mut state);
        let reply = match ended {
            Ok(()) => slot.take().ok_or(failed(EIO))?,
            Err(cause) => slot.abandon().ok_or(Unanswered::Abandoned(cause))?,
        };
        reply
            .map(|frame| ReplyFrame { id, frame })
            .map_err(|errno| failed(error(errno)))
    }

    pub(crate) fn open_session(&self, file: SessionFile) -> Result<SessionId> {
        let node = RBTreeNodeReservation::new(GFP_KERNEL)?;
        let mut ack = self.prepare_detached(HOLD_ACK_LEN, REPLY_LEN)?;
        let mut guard = self.state.lock();
        let state = &mut *guard;
        reserve_prepared(&mut state.closing, &mut state.prepared)?;
        drop(guard);
        let request = Request::OpenSession { file };
        let opened = self.call(&request, REPLY_LEN, Wait::Interruptible);
        let opened = opened.map_err(Unanswered::error).and_then(|mut frame| {
            match frame.reply().map_err(error)? {
                Reply::SessionOpened { session } => Ok(session),
                Reply::Failed(errno) => Err(error(errno)),
                _ => Err(EIO),
            }
        });
        let mut state = self.state.lock();
        match opened {
            Ok(session) => {
                ack.confirms = Some(session);
                let holds = Holds {
                    ack: Some(ack),
                    held: false,
                    owed: false,
                };
                state.holds.insert(node.into_node(session, holds));
            }
            Err(_) => state.prepared = state.prepared.saturating_sub(1),
        }
        opened
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn resumes(&self) -> u64 {
        self.resumes.load(Ordering::Acquire)
    }

    pub(crate) fn resumed_now(
        &self,
        sessions: impl IntoIterator<Item = SessionId>,
    ) -> Option<Resumed<'_>> {
        let state = self.state.lock();
        if state.draining_faults > 0 {
            return None;
        }
        let waits = |session| {
            let holds = state.holds.get(&session);
            holds.is_some_and(|holds| holds.held || !state.sessions.has(session))
        };
        if sessions.into_iter().any(waits) {
            return None;
        }
        Some(Resumed { link: self, state })
    }

    pub(crate) fn wait_resumed(&self, seen: u64) -> Result<(), Errno> {
        // SAFETY: the queue and the count are valid as long as the link, and the count changes
        // before the queue is woken.
        let waited =
            unsafe { sys::ftlproxy_wait_changed(self.resumed.get(), self.resumes.as_ptr(), seen) };
        if waited == 0 {
            Ok(())
        } else {
            Err(Errno::EINTR)
        }
    }

    pub(crate) fn new_share(&self) -> ShareId {
        ShareId(self.next_share.fetch_add(1, Ordering::Relaxed))
    }

    pub(crate) fn region(&self) -> Option<&ShmRegion> {
        self.region.as_ref()
    }

    pub(crate) fn map_region(&self, object: SessionObject) -> Result<u64> {
        let ack = self.prepare_detached(OBJECT_REQUEST_LEN, REPLY_LEN)?;
        self.add_ack(object, ack)?;
        let called = self.call(&Request::MapRegion(object), REPLY_LEN, Wait::Killable);
        let mut frame = called.map_err(Unanswered::error)?;
        match frame.reply().map_err(error)? {
            Reply::Mapped { offset } => Ok(offset),
            Reply::Failed(errno) => Err(error(errno)),
            _ => Err(EIO),
        }
    }

    /// Maps the first `len` bytes of the host file of `session` into the shared memory region, and
    /// returns where they lie in it and whether the host maps them for writes.
    pub(crate) fn map_file(&self, session: SessionId, len: u64) -> Result<(u64, bool)> {
        let called = self.call(
            &Request::MapFile { session, len },
            REPLY_LEN,
            Wait::Killable,
        );
        let mut frame = called.map_err(Unanswered::error)?;
        match frame.reply().map_err(error)? {
            Reply::FileMapped { offset, writable } => Ok((offset, writable)),
            Reply::Failed(errno) => Err(error(errno)),
            _ => Err(EIO),
        }
    }

    pub(crate) fn release_region(&self) -> Result {
        if self.region.is_none() {
            return Ok(());
        }
        let limit = Msecs::try_from(RELEASE_LIMIT.as_millis()).map_err(|_| ERANGE)?;
        let mut state = self.state.lock();
        state.region_released = true;
        self.unmap(&mut state, None);
        if !state.backend_may_map_objects() {
            return Ok(());
        }
        drop(state);
        let wait = CallWait::Limited(msecs_to_jiffies(limit));
        let called = self.call_within(&Request::ReleaseRegion, REPLY_LEN, wait);
        let mut frame = called.map_err(Unanswered::error)?;
        match frame.reply().map_err(error)? {
            Reply::Released => Ok(()),
            Reply::Failed(errno) => Err(error(errno)),
            _ => Err(EIO),
        }
    }

    pub(crate) fn register(&self, node: RBTreeNode<SessionObject, Registered>) {
        self.state.lock().objects.insert(node);
    }

    /// Registers `file`, whose mappings map the host file of `session`, until
    /// [`Link::unregister_file`].
    pub(crate) fn register_file(&self, session: SessionId, file: RegisteredFile) -> Result {
        let node = RBTreeNode::new(session, file, GFP_KERNEL)?;
        let replaced = self.state.lock().files.insert(node);
        if replaced.is_some() {
            self.warn(format_args!("a second file of session {}", session.0));
        }
        Ok(())
    }

    pub(crate) fn unregister_file(&self, session: SessionId) {
        let removed = self.state.lock().files.remove(&session);
        if removed.is_none() {
            self.warn(format_args!(
                "no file of session {} to unregister",
                session.0
            ));
        }
    }

    pub(crate) fn unregister(&self, object: SessionObject) {
        let mut state = self.state.lock();
        if let Some(registered) = state.objects.remove(&object) {
            state.prepared = state.prepared.saturating_sub(registered.acks.len());
        }
    }

    pub(crate) fn check(&self, session: SessionId) -> Result {
        self.state.lock().sessions.check(session).map_err(error)
    }

    pub(crate) fn close_session(&self, session: SessionId) {
        let mut state = self.state.lock();
        state.end(|ended| ended == session);
        loop {
            let queues = state.session_queues.keys();
            let Some(key) = queues.copied().find(|key| key.0 == session) else {
                break;
            };
            state.session_queues.remove(&key);
        }
        let reason = Errno::ECANCELED;
        state.display_watches.cancel_session(session);
        state.watches.lose(&Loss::Session { session, reason });
        state.woken = state.woken.wrapping_add(1);
        self.close(&mut state, session);
        drop(state);
        self.notify_events();
    }

    pub(crate) fn queue(&self, session: SessionId, queue: QueueId) -> Option<WalkQueue> {
        let state = self.state.lock();
        match state.session_queues.get(&(session, queue)) {
            Some(SessionQueue {
                kind: QueueKind::User(queue),
                ..
            }) => Some(*queue),
            _ => None,
        }
    }

    pub(crate) fn queue_banned(&self, session: SessionId, queue: QueueId) -> Result<bool, Errno> {
        let state = self.state.lock();
        state.sessions.check(session)?;
        match state.session_queues.get(&(session, queue)) {
            Some(SessionQueue {
                kind: QueueKind::User(_),
                banned,
                ..
            }) => Ok(*banned),
            _ => Err(Errno::ENOENT),
        }
    }

    pub(crate) fn ban_queue(&self, session: SessionId, queue: QueueId) {
        self.state.lock().ban_queue(session, queue);
    }

    pub(crate) fn add_queue(
        &self,
        session: SessionId,
        id: QueueId,
        queue: WalkQueue,
        room: QueueRoom,
    ) -> Result<(), Errno> {
        self.insert_queue(session, id, QueueKind::User(queue), room)
    }

    pub(crate) fn add_bind_queue(
        &self,
        session: SessionId,
        id: QueueId,
        room: QueueRoom,
    ) -> Result<(), Errno> {
        self.insert_queue(session, id, QueueKind::VmBind, room)
    }

    /// # Errors
    ///
    /// Fails with `EIO` when the session already has a queue with the id `id`, which it keeps.
    fn insert_queue(
        &self,
        session: SessionId,
        id: QueueId,
        kind: QueueKind,
        room: QueueRoom,
    ) -> Result<(), Errno> {
        let mut state = self.state.lock();
        if state.session_queues.get(&(session, id)).is_some() {
            return Err(Errno::EIO);
        }
        let mut track = Track::new();
        if state.sessions.check(session).is_err() {
            track.end(Errno::ECANCELED);
        }
        let added = SessionQueue {
            kind,
            track,
            banned: false,
        };
        let replaced = state
            .session_queues
            .insert(room.into_node((session, id), added));
        debug_assert!(replaced.is_none());
        Ok(())
    }

    pub(crate) fn remove_queue(&self, session: SessionId, queue: QueueId) {
        let removed = self.state.lock().session_queues.remove(&(session, queue));
        if let Some(mut removed) = removed {
            removed.track.end(Errno::ECANCELED);
            self.notify_events();
        }
    }

    pub(crate) fn submitted(
        &self,
        session: SessionId,
        fence: Fence,
        room: Option<ProxyRoom>,
    ) -> Option<FenceRef> {
        let mut state = self.state.lock();
        let ended = state.ended;
        let Some(found) = state.session_queues.get_mut(&(session, fence.queue)) else {
            let ended =
                |room| fence::ended_proxy(ended, self.id, session, fence, room, Errno::ECANCELED);
            return room.map(ended);
        };
        found.track.submit(fence.point.get());
        room.map(|room| found.track.proxy(self.id, session, fence, room))
    }

    pub(crate) fn add_display_watch(
        &self,
        session: SessionId,
        token: DisplayToken,
        point: u64,
        fence: FenceRef,
        room: DisplayWatchRoom,
    ) -> Result<u64, Errno> {
        let mut state = self.state.lock();
        if state.queues.is_none() || state.sessions.check(session).is_err() {
            fence.signal(Err(Errno::ECANCELED));
            return Err(Errno::ECANCELED);
        }
        Ok(state
            .display_watches
            .register(session, token, point, fence, room))
    }

    pub(crate) fn cancel_display_watch(&self, id: u64) {
        self.state.lock().display_watches.cancel_watch(id);
    }

    pub(crate) fn cancel_display_token(&self, session: SessionId, token: DisplayToken) {
        self.state
            .lock()
            .display_watches
            .cancel_token(session, token);
    }

    pub(crate) fn wait_idle(&self, session: SessionId, queue: QueueId) -> Result<(), Errno> {
        let mut state = self.state.lock();
        let busy = |state: &State| {
            let found = state.session_queues.get(&(session, queue));
            found.is_some_and(|found| !found.track.idle())
        };
        while busy(&state) {
            if self.events.wait_interruptible(&mut state) {
                return Err(errno(ERESTARTSYS));
            }
        }
        Ok(())
    }

    pub(crate) fn wait_point(&self, session: SessionId, fence: Fence) -> Result<(), Errno> {
        loop {
            let seen = self.events_seq.load(Ordering::Acquire);
            let pending = {
                let state = self.state.lock();
                let found = state.session_queues.get(&(session, fence.queue));
                found.is_some_and(|found| found.track.signals(fence.point.get()).is_none())
            };
            if !pending {
                return Ok(());
            }
            // SAFETY: the wait queue and sequence counter are valid as long as the link, and the
            // counter advances before the wait queue is woken.
            let waited = unsafe {
                sys::ftlproxy_wait_changed(self.events_wq.get(), self.events_seq.as_ptr(), seen)
            };
            if waited != 0 {
                return Err(Errno::EINTR);
            }
        }
    }

    fn start_watch(&self, session: SessionId) -> Result<WatchId, Errno> {
        let mut cancel = self
            .prepare_detached(CANCEL_WATCH_LEN, REPLY_LEN)
            .map_err(errno)?;
        let room = RBTreeNodeReservation::new(GFP_KERNEL).map_err(|_| Errno::ENOMEM)?;
        let mut guard = self.state.lock();
        let state = &mut *guard;
        reserve_prepared(&mut state.closing, &mut state.prepared).map_err(errno)?;
        let Ok(watch) = state.watches.start(session) else {
            state.prepared = state.prepared.saturating_sub(1);
            return Err(Errno::ENOMEM);
        };
        cancel.cancels = Some((session, watch));
        state
            .cancels
            .insert(room.into_node((session, watch), cancel));
        Ok(watch)
    }

    pub(crate) fn watch_state(&self, session: SessionId, watch: WatchId) -> Option<WatchState> {
        self.state.lock().watches.state(session, watch)
    }

    pub(crate) fn cancel_watch(&self, session: SessionId, watch: WatchId) {
        let mut guard = self.state.lock();
        let Some(cancel) = guard.cancels.remove(&(session, watch)) else {
            return;
        };
        if guard.watches.cancel(session, watch) == Some(WatchState::Running) {
            let request = Request::<&[u8]>::CancelWatch { session, watch };
            self.send_prepared(&mut guard, cancel, &request, None);
        } else {
            guard.prepared = guard.prepared.saturating_sub(1);
        }
    }

    fn forget_watch(&self, session: SessionId, watch: WatchId) {
        let mut state = self.state.lock();
        state.watches.forget(session, watch);
        if state.cancels.remove(&(session, watch)).is_some() {
            state.prepared = state.prepared.saturating_sub(1);
        }
    }

    pub(crate) fn wake(&self) {
        let mut state = self.state.lock();
        state.woken = state.woken.wrapping_add(1);
        drop(state);
        self.notify_events();
    }

    fn notify_events(&self) {
        self.events_seq.fetch_add(1, Ordering::Release);
        self.events.notify_all();
        // SAFETY: the wait queue is valid as long as the link.
        unsafe { sys::ftlproxy_wake_all(self.events_wq.get()) };
    }

    pub(crate) fn woken(&self) -> u64 {
        self.state.lock().woken
    }

    pub(crate) fn wait_events(&self, seen: u64, jiffies: usize) -> CondVarTimeoutResult {
        let mut state = self.state.lock();
        if state.woken != seen {
            return CondVarTimeoutResult::Woken { jiffies };
        }
        self.events.wait_interruptible_timeout(&mut state, jiffies)
    }

    pub(crate) fn prepare_close(&self, request_len: usize, reply_len: usize) -> Result<Close> {
        let close = self.prepare_detached(request_len, reply_len)?;
        let mut guard = self.state.lock();
        let state = &mut *guard;
        reserve_prepared(&mut state.closing, &mut state.prepared)?;
        Ok(Close(close))
    }

    pub(crate) fn send_close(
        &self,
        close: Close,
        request: &Request<&[u8]>,
        held: Option<KBox<dyn Send>>,
    ) {
        let Close(close) = close;
        self.send_prepared(&mut self.state.lock(), close, request, held);
    }

    fn send_prepared(
        &self,
        state: &mut MutexGuard<'_, State>,
        mut prepared: KBox<InFlight>,
        request: &Request<&[u8]>,
        held: Option<KBox<dyn Send>>,
    ) {
        state.prepared = state.prepared.saturating_sub(1);
        if state.queues_for(&prepared).is_none() {
            core::mem::forget(held);
            return self.complete(state, prepared, Err(Errno::ECANCELED));
        }
        let mut frame = Bytes(core::mem::take(&mut prepared.frame));
        if request.encode(prepared.id, &mut frame).is_err() {
            self.warn(format_args!("request {} does not fit", prepared.id.0));
            core::mem::forget(held);
            return self.complete(state, prepared, Err(Errno::EIO));
        }
        prepared.frame = frame.0;
        prepared.held = held;
        if let Err((_, unsent)) = state.submit(prepared) {
            if let Err(full) = state.closing.push_within_capacity(unsent) {
                let mut full = full.0;
                self.warn(format_args!("no room to send request {}", full.id.0));
                core::mem::forget(full.held.take());
                self.complete(state, full, Err(Errno::EIO));
            }
        }
    }

    fn prepare_detached(&self, request_len: usize, reply_len: usize) -> Result<KBox<InFlight>> {
        let id = RequestId(self.next_request.fetch_add(1, Ordering::Relaxed));
        Ok(KBox::new(
            InFlight {
                id,
                frame: KVVec::with_capacity(request_len, GFP_KERNEL)?,
                reply: KVVec::from_elem(0, reply_len, GFP_KERNEL)?,
                pending: Pending::new(&self.state, Slot::Abandoned)?,
                opens: false,
                maps: None,
                cancels: None,
                confirms: None,
                closes: None,
                releases_region: false,
                device_losses: 0,
                held: None,
            },
            GFP_KERNEL,
        )?)
    }

    fn add_ack(&self, object: SessionObject, ack: KBox<InFlight>) -> Result {
        let mut guard = self.state.lock();
        let State {
            objects,
            region_released,
            closing,
            prepared,
            ..
        } = &mut *guard;
        if *region_released {
            return Err(error(Errno::ECANCELED));
        }
        let registered = objects.get_mut(&object).ok_or(EINVAL)?;
        registered.acks.reserve(1, GFP_KERNEL)?;
        reserve_prepared(closing, prepared)?;
        let _room_reserved_above = registered.acks.push_within_capacity(ack);
        Ok(())
    }

    pub(crate) fn cancel_close(&self, close: Close) {
        let mut state = self.state.lock();
        state.prepared = state.prepared.saturating_sub(1);
        drop(close);
    }

    fn prepare(
        &self,
        request: &Request<&[u8]>,
        reply_len: usize,
        pending: Arc<Pending>,
    ) -> Result<KBox<InFlight>> {
        let id = RequestId(self.next_request.fetch_add(1, Ordering::Relaxed));
        let mut frame = Bytes::default();
        request.encode(id, &mut frame).map_err(|_| ENOMEM)?;
        Ok(KBox::new(
            InFlight {
                id,
                frame: frame.0,
                reply: KVVec::from_elem(0, reply_len, GFP_KERNEL)?,
                pending,
                opens: matches!(request, Request::OpenSession { .. }),
                maps: match request {
                    Request::MapRegion(object) => Some(*object),
                    _ => None,
                },
                cancels: None,
                confirms: None,
                closes: match request {
                    Request::CloseSession { session } => Some(*session),
                    _ => None,
                },
                releases_region: matches!(request, Request::ReleaseRegion),
                device_losses: 0,
                held: None,
            },
            GFP_KERNEL,
        )?)
    }

    fn wait_faults(&self, state: &mut MutexGuard<'_, State>) {
        if state.active_faults == 0 {
            return;
        }
        state.draining_faults += 1;
        while state.active_faults > 0 {
            self.faults_done.wait(state);
        }
        state.draining_faults -= 1;
        if state.draining_faults == 0 {
            self.resume_all();
        }
    }

    fn unmap(&self, state: &mut MutexGuard<'_, State>, of: Option<SessionId>) {
        self.unmap_in(
            state,
            |state| &state.objects,
            |object| of.is_none_or(|session| object.session == session),
        );
        self.unmap_in(
            state,
            |state| &state.files,
            |session| of.is_none_or(|ended| *session == ended),
        );
    }

    fn unmap_in<K, V: Mapped<K>>(
        &self,
        state: &mut MutexGuard<'_, State>,
        tree: impl Fn(&State) -> &RBTree<K, V>,
        ends: impl Fn(&K) -> bool,
    ) {
        if !tree(state).keys().any(&ends) {
            return;
        }
        self.wait_faults(state);
        for (key, entry) in tree(state).iter() {
            if ends(key) {
                // SAFETY: the entry is registered, and the link is locked.
                if let Some(placed) = unsafe { entry.detach(key) } {
                    // SAFETY: the entry is registered, and the link is locked.
                    unsafe { entry.zap() };
                    drop(placed);
                }
            }
        }
    }

    fn complete(
        &self,
        state: &mut MutexGuard<'_, State>,
        request: KBox<InFlight>,
        result: Result<u32, Errno>,
    ) {
        if let Some(session) = request.confirms {
            return self.confirmed(state, session, request);
        }
        let InFlight {
            id,
            mut reply,
            pending,
            opens,
            maps,
            cancels,
            closes,
            device_losses,
            ..
        } = KBox::into_inner(request);
        if let Some(object) = maps {
            state.answered(object);
        }
        if let Some((session, watch)) = cancels {
            state.watches.forget(session, watch);
        }
        if let Some(session) = closes {
            self.end_holds(state, session);
        }
        let mut reply = result.and_then(|written| {
            let written = usize::try_from(written).map_err(|_| Errno::EIO)?;
            if written > reply.len() {
                return Err(Errno::EIO);
            }
            reply.truncate(written);
            Ok(reply)
        });
        let opened = match &mut reply {
            Ok(frame) if opens => match Reply::decode_for(frame, id) {
                Ok(Reply::SessionOpened { session }) => Some(session),
                _ => None,
            },
            _ => None,
        };
        if let Some(session) = opened {
            if state.sessions.opened(session, device_losses).is_err() {
                self.warn(format_args!("no memory to record session {}", session.0));
                self.send_close_session(state, session);
            }
        }
        let unclaimed = pending.reply.access_mut(state).complete(reply);
        // SAFETY: the completion is valid while the pending request is.
        unsafe { sys::complete_all(pending.replied.get()) };
        if let (Some(Ok(_)), Some(session)) = (unclaimed, opened) {
            self.close(state, session);
        }
    }

    fn close(&self, state: &mut MutexGuard<'_, State>, session: SessionId) {
        if state.sessions.close(session) {
            self.unmap(state, Some(session));
            self.send_close_session(state, session);
        }
    }

    fn lost(&self, state: &mut MutexGuard<'_, State>, loss: &Loss) {
        state.sessions.apply(loss);
        match *loss {
            Loss::Session { session, .. } => {
                for (object, registered) in state.objects.iter() {
                    if object.session == session {
                        // SAFETY: the object is registered, and the link is locked.
                        unsafe { registered.object.mark_lost() };
                    }
                }
                self.unmap(state, Some(session));
                state.end(|ended| ended == session);
                state.display_watches.cancel_session(session);
                self.resume(state, session);
            }
            Loss::Device => {
                for registered in state.objects.values() {
                    // SAFETY: the object is registered, and the link is locked.
                    unsafe { registered.object.mark_lost() };
                }
                self.unmap(state, None);
                state.end(|_| true);
                state.display_watches.cancel_all();
                for holds in state.holds.values_mut() {
                    holds.held = false;
                }
                self.resume_all();
            }
        }
        state.watches.lose(loss);
    }

    fn hold(&self, state: &mut MutexGuard<'_, State>, session: SessionId) {
        let Some(holds) = state.holds.get_mut(&session) else {
            return self.warn(format_args!(
                "a hold of session {} that is not open",
                session.0
            ));
        };
        holds.held = true;
        self.wait_faults(state);
        let Some(holds) = state.holds.get_mut(&session) else {
            return;
        };
        if !holds.held {
            return;
        }
        let ack = holds.ack.take();
        if ack.is_none() {
            holds.owed = true;
        }
        for (object, registered) in state.objects.iter() {
            if object.session == session {
                // SAFETY: the object is registered, and the link is locked.
                unsafe { registered.object.zap() };
            }
        }
        if let Some(ack) = ack {
            self.send_prepared(state, ack, &Request::HoldAck(session), None);
        }
    }

    fn resume(&self, state: &mut State, session: SessionId) {
        if let Some(holds) = state.holds.get_mut(&session) {
            holds.held = false;
        }
        self.resume_all();
    }

    fn resume_all(&self) {
        self.resumes.fetch_add(1, Ordering::Release);
        // SAFETY: the queue is valid as long as the link.
        unsafe { sys::ftlproxy_wake_all(self.resumed.get()) };
    }

    fn confirmed(
        &self,
        state: &mut MutexGuard<'_, State>,
        session: SessionId,
        mut ack: KBox<InFlight>,
    ) {
        let Some(holds) = state.holds.get_mut(&session) else {
            return;
        };
        let owed = core::mem::take(&mut holds.owed);
        let inner = &mut **state;
        if reserve_prepared(&mut inner.closing, &mut inner.prepared).is_err() {
            return self.warn(format_args!(
                "no memory to confirm holds of session {}",
                session.0
            ));
        }
        ack.id = RequestId(self.next_request.fetch_add(1, Ordering::Relaxed));
        ack.frame.clear();
        if owed {
            self.send_prepared(state, ack, &Request::HoldAck(session), None);
        } else if let Some(holds) = state.holds.get_mut(&session) {
            holds.ack = Some(ack);
        }
    }

    fn send_close_session(&self, state: &mut State, session: SessionId) {
        let Err(refused) = self.queue_close_session(state, session) else {
            return;
        };
        if refused == ENOMEM {
            self.warn(format_args!("no memory to close session {}", session.0));
        }
        self.end_holds(state, session);
    }

    fn queue_close_session(&self, state: &mut State, session: SessionId) -> Result {
        let close = Request::<&[u8]>::CloseSession { session };
        let pending = Pending::new(&self.state, Slot::Abandoned)?;
        let request = self.prepare(&close, REPLY_LEN, pending)?;
        let Err((sent, unsent)) = state.submit(request) else {
            return Ok(());
        };
        if sent != ENOSPC {
            return Err(sent);
        }
        let room = state.prepared.saturating_add(1);
        state.closing.reserve(room, GFP_KERNEL)?;
        let _room_reserved_above = state.closing.push_within_capacity(unsent);
        Ok(())
    }

    fn end_holds(&self, state: &mut State, session: SessionId) {
        if let Some(holds) = state.holds.remove(&session) {
            if holds.ack.is_some() {
                state.prepared = state.prepared.saturating_sub(1);
            }
            self.resume_all();
        }
    }

    fn release(&self, state: &mut MutexGuard<'_, State>, object: SessionObject) {
        if state.objects.get(&object).is_none() {
            return;
        }
        self.wait_faults(state);
        let ack = {
            let Some(registered) = state.objects.get_mut(&object) else {
                return;
            };
            // SAFETY: the object is registered, and the link is locked.
            let placed = unsafe { registered.object.begin_release(object) };
            if placed.is_some() {
                // SAFETY: the object is registered, and the link is locked.
                unsafe { registered.object.zap() };
            }
            drop(placed);
            let ack = registered.acks.pop();
            if ack.is_none() {
                self.warn(format_args!(
                    "no confirmation is prepared for the release of object {}",
                    object.object
                ));
            }
            ack
        };
        if let Some(ack) = ack {
            self.send_prepared(state, ack, &Request::ReleaseAck(object), None);
        }
        if let Some(registered) = state.objects.get(&object) {
            // SAFETY: the object is registered, and the link is locked.
            unsafe { registered.object.end_release() };
        }
        self.resume_all();
    }

    fn take_returned(&self) {
        let mut completed = false;
        loop {
            let mut guard = self.state.lock();
            let returned = guard.queues.as_mut().and_then(|q| q.requests.pop());
            let Some((mut request, written)) = returned else {
                break;
            };
            let held = request.held.take().map(|held| {
                let id = request.id;
                let release = usize::try_from(written).ok().is_some_and(|len| {
                    request.reply.get_mut(..len).is_some_and(|frame| {
                        matches!(
                            Reply::decode_for(frame, id),
                            Ok(Reply::Called(Executed {
                                called: Called { result: Ok(_), .. },
                                ..
                            }) | Reply::Failed(Errno::EINVAL))
                        )
                    })
                });
                (held, release)
            });
            self.complete(&mut guard, request, Ok(written));
            drop(guard);
            if let Some((held, release)) = held {
                if release {
                    drop(held);
                } else {
                    core::mem::forget(held);
                }
            }
            completed = true;
        }
        let mut guard = self.state.lock();
        {
            let state = &mut *guard;
            state.closing.reverse();
            while let Some(close) = state.closing.pop() {
                if let Err((_, unsent)) = state.submit(close) {
                    let _room_left_by_the_pop = state.closing.push_within_capacity(unsent);
                    break;
                }
            }
            state.closing.reverse();
        }
        let mut posted = false;
        let woken = guard.woken;
        while let Some((buffer, written)) = guard.queues.as_mut().and_then(|q| q.events.pop()) {
            let mut buffer = buffer;
            guard.woken = guard.woken.wrapping_add(1);
            match usize::try_from(written)
                .ok()
                .filter(|len| *len <= EVENT_LEN)
            {
                Some(len) => match Event::decode(&mut buffer.0[..len]) {
                    Ok(Event::Lost(loss)) => self.lost(&mut guard, &loss),
                    Ok(Event::Release(object)) => self.release(&mut guard, object),
                    Ok(Event::Hold(session)) => self.hold(&mut guard, session),
                    Ok(Event::Resume(session)) => self.resume(&mut guard, session),
                    Ok(Event::FenceSignalled { session, fence }) => {
                        let key = (session, fence.queue);
                        if let Some(found) = guard.session_queues.get_mut(&key) {
                            found.track.complete(fence.point.get());
                        }
                    }
                    Ok(Event::WatchFired {
                        session,
                        watch,
                        result,
                    }) => guard.watches.fired(session, watch, result),
                    Ok(Event::DisplayTimelineSignalled {
                        session,
                        token,
                        point,
                    }) => guard.display_watches.signal(session, token, point),
                    Ok(Event::QueueBanned { session, queue }) => guard.ban_queue(session, queue),
                    Err(broken) => self.warn(format_args!("an event does not decode: {broken:?}")),
                },
                None => self.warn(format_args!("an event of {written} bytes does not fit")),
            }
            let Some(queues) = guard.queues.as_mut() else {
                break;
            };
            match queues.events.add(buffer) {
                Ok(()) => posted = true,
                Err((failed, _)) => {
                    self.warn(format_args!("an event buffer is lost: {failed:?}"));
                }
            }
        }
        if let (true, Some(queues)) = (posted, guard.queues.as_mut()) {
            queues.events.kick();
        }
        let events = guard.woken != woken;
        drop(guard);
        if completed {
            self.room.notify_all();
        }
        if events {
            self.notify_events();
        }
    }

    fn warn(&self, message: core::fmt::Arguments<'_>) {
        // SAFETY: the device is valid while the link is up.
        let device: &Device = unsafe { Device::from_raw(&raw mut (*self.vdev.as_ptr()).dev) };
        dev_warn!(device, "{message}\n");
    }
}

impl State {
    fn submit(&mut self, mut request: KBox<InFlight>) -> Result<(), (Error, KBox<InFlight>)> {
        request.device_losses = self.sessions.device_losses();
        let maps = request.maps;
        let Some(queues) = self.queues_for(&request) else {
            return Err((error(Errno::ECANCELED), request));
        };
        queues.requests.add(request)?;
        queues.requests.kick();
        if let Some(registered) = maps.and_then(|object| self.objects.get_mut(&object)) {
            registered.in_flight += 1;
        }
        Ok(())
    }

    fn queues_for(&mut self, request: &InFlight) -> Option<&mut Queues<InFlight, EventBuffer>> {
        let refused = self.region_released && !request.releases_region;
        self.queues.as_mut().filter(|_| !refused)
    }

    fn backend_may_map_objects(&self) -> bool {
        !self.holds.is_empty()
    }

    fn answered(&mut self, object: SessionObject) {
        let Some(registered) = self.objects.get_mut(&object) else {
            return;
        };
        registered.in_flight = registered.in_flight.saturating_sub(1);
        let needed = registered.in_flight.saturating_add(1);
        let surplus = registered.acks.len().saturating_sub(needed);
        registered.acks.truncate(needed.min(registered.acks.len()));
        self.prepared = self.prepared.saturating_sub(surplus);
    }

    fn ban_queue(&mut self, session: SessionId, queue: QueueId) {
        if let Some(found) = self.session_queues.get_mut(&(session, queue)) {
            found.banned = true;
        }
    }

    fn end(&mut self, ends: impl Fn(SessionId) -> bool) {
        for ((session, _), found) in self.session_queues.iter_mut() {
            if ends(*session) {
                found.track.end(Errno::ECANCELED);
            }
        }
    }
}

fn reserve_prepared(closing: &mut KVec<KBox<InFlight>>, prepared: &mut usize) -> Result {
    let room = prepared.checked_add(1).ok_or(ENOMEM)?;
    closing.reserve(room, GFP_KERNEL)?;
    *prepared = room;
    Ok(())
}

trait Mapped<K> {
    /// # Safety
    ///
    /// The entry is registered, and the link is locked.
    unsafe fn detach(&self, key: &K) -> Option<Placed>;

    /// # Safety
    ///
    /// The entry is registered, and the link is locked.
    unsafe fn zap(&self);
}

impl Mapped<SessionObject> for Registered {
    unsafe fn detach(&self, key: &SessionObject) -> Option<Placed> {
        // SAFETY: the caller vouches for registration and the link lock.
        unsafe { self.object.detach(*key) }
    }

    unsafe fn zap(&self) {
        // SAFETY: the caller vouches for registration and the link lock.
        unsafe { self.object.zap() };
    }
}

impl Mapped<SessionId> for RegisteredFile {
    unsafe fn detach(&self, _: &SessionId) -> Option<Placed> {
        // SAFETY: the caller vouches for registration and the link lock.
        unsafe { RegisteredFile::detach(self) }
    }

    unsafe fn zap(&self) {
        // SAFETY: the caller vouches for registration and the link lock.
        unsafe { RegisteredFile::zap(self) };
    }
}

impl Registered {
    pub(crate) fn new(object: RegisteredObject) -> Registered {
        Registered {
            object,
            acks: KVec::new(),
            in_flight: 0,
        }
    }
}

impl ReplyFrame {
    pub(crate) fn reply(&mut self) -> Result<Reply<&mut [u8]>, Errno> {
        Reply::decode_for(&mut self.frame, self.id).map_err(|_| Errno::EIO)
    }
}

impl Pending {
    fn new(state: &Mutex<State>, initial: Slot<KVVec<u8>>) -> Result<Arc<Self>> {
        Arc::pin_init(
            pin_init!(Self {
                reply: LockedBy::new(state, initial),
                // SAFETY: `init_completion` initializes the completion it is passed.
                replied <- Opaque::ffi_init(|slot| unsafe { sys::init_completion(slot) }),
            }),
            GFP_KERNEL,
        )
    }
}

impl Unanswered {
    pub(crate) fn error(self) -> Error {
        match self {
            Unanswered::Failed(error) | Unanswered::Abandoned(error) => error,
        }
    }
}

impl CallWait {
    fn for_room(self, room: &CondVar, state: &mut MutexGuard<'_, State>) -> Result<CallWait> {
        match self {
            CallWait::Unlimited(_) => {
                if room.wait_interruptible(state) {
                    Err(ERESTARTSYS)
                } else {
                    Ok(self)
                }
            }
            CallWait::Limited(left) => match room.wait_interruptible_timeout(state, left) {
                CondVarTimeoutResult::Woken { jiffies } => Ok(CallWait::Limited(jiffies)),
                CondVarTimeoutResult::Timeout => Err(ETIMEDOUT),
                CondVarTimeoutResult::Signal { .. } => Err(ERESTARTSYS),
            },
        }
    }

    /// # Safety
    ///
    /// `replied` is a valid completion until the sleep ends.
    unsafe fn for_reply(self, replied: *mut sys::completion) -> Result {
        match self {
            CallWait::Unlimited(wait) => {
                // SAFETY: the caller vouches for the completion. The link keeps the completions of
                // its requests as C completions, which only the C functions wait for.
                let interrupted = unsafe {
                    match wait {
                        Wait::Interruptible => sys::wait_for_completion_interruptible(replied),
                        Wait::Killable => sys::wait_for_completion_killable(replied),
                    }
                };
                if interrupted == 0 {
                    Ok(())
                } else {
                    Err(ERESTARTSYS)
                }
            }
            CallWait::Limited(jiffies) => {
                // SAFETY: the caller vouches for the completion, a C completion as above.
                match unsafe { sys::wait_for_completion_killable_timeout(replied, jiffies) } {
                    0 => Err(ETIMEDOUT),
                    left if left > 0 => Ok(()),
                    _ => Err(ERESTARTSYS),
                }
            }
        }
    }
}

impl Buffers for InFlight {
    fn parts(&mut self) -> (&[u8], &mut [u8]) {
        (&self.frame, &mut self.reply)
    }
}

impl Buffers for EventBuffer {
    fn parts(&mut self) -> (&[u8], &mut [u8]) {
        (&[], &mut self.0)
    }
}

impl share::Liveness for Resumed<'_> {
    fn live(&self, session: SessionId) -> bool {
        self.state.sessions.check(session).is_ok()
    }
}

impl share::Liveness for Link {
    fn live(&self, session: SessionId) -> bool {
        self.check(session).is_ok()
    }
}

impl SessionMap for Tree {
    fn get(&self, session: SessionId) -> Option<Liveness> {
        self.0.get(&session).copied()
    }

    fn insert(&mut self, session: SessionId, liveness: Liveness) -> Result<(), OutOfMemory> {
        if let Some(known) = self.0.get_mut(&session) {
            *known = liveness;
            return Ok(());
        }
        self.0
            .try_create_and_insert(session, liveness, GFP_KERNEL)
            .map(drop)
            .map_err(|_| OutOfMemory)
    }

    fn remove(&mut self, session: SessionId) -> bool {
        self.0.remove(&session).is_some()
    }

    fn lose_all(&mut self) {
        for liveness in self.0.values_mut() {
            *liveness = Liveness::Lost;
        }
    }

    fn clear(&mut self) {
        self.0 = RBTree::new();
    }
}

struct WatchList(KVec<WatchRecord>);

impl core::ops::Deref for WatchList {
    type Target = [WatchRecord];

    fn deref(&self) -> &[WatchRecord] {
        &self.0
    }
}

impl core::ops::DerefMut for WatchList {
    fn deref_mut(&mut self) -> &mut [WatchRecord] {
        &mut self.0
    }
}

impl List for WatchList {
    fn push(&mut self, record: WatchRecord) -> Result<(), OutOfMemory> {
        self.0.push(record, GFP_KERNEL).map_err(|_| OutOfMemory)
    }

    fn remove(&mut self, index: usize) -> Option<WatchRecord> {
        if index >= self.0.len() {
            return None;
        }
        let last = self.0.pop()?;
        match self.0.get_mut(index) {
            Some(record) => Some(core::mem::replace(record, last)),
            None => Some(last),
        }
    }
}

#[derive(Default)]
pub(crate) struct Bytes(KVVec<u8>);

impl core::ops::Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl core::ops::DerefMut for Bytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl Buffer for Bytes {
    fn append(&mut self, bytes: &[u8]) -> Result<(), OutOfMemory> {
        self.0
            .extend_from_slice(bytes, GFP_KERNEL)
            .map_err(|_| OutOfMemory)
    }

    fn grow(&mut self, len: usize) -> Result<&mut [u8], OutOfMemory> {
        let start = self.0.len();
        self.0
            .extend_with(len, 0, GFP_KERNEL)
            .map_err(|_| OutOfMemory)?;
        self.0.get_mut(start..).ok_or(OutOfMemory)
    }
}

impl WorkItem for Link {
    type Pointer = Arc<Link>;

    fn run(link: Arc<Link>) {
        link.take_returned();
    }
}

unsafe extern "C" fn returned(vq: *mut sys::virtqueue) {
    // SAFETY: while a device has queues, its private pointer has a reference of its link.
    let link = unsafe { ArcBorrow::<Link>::from_raw((*(*vq).vdev).priv_.cast()) };
    // SAFETY: the per-CPU system queue exists from boot on and is never destroyed.
    let queue = unsafe { Queue::from_raw(sys::system_percpu_wq) };
    let _queued_work_removes_it_too = queue.enqueue(Arc::from(link));
}
