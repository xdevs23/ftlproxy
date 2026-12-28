// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::fs::File;
use std::os::unix::thread::JoinHandleExt;
use std::sync::Arc;
use std::sync::atomic::{self, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};

use ftlproxy_core::driver::Condition;
use ftlproxy_executor::{CallError, Events};
use ftlproxy_host_driver::{HostVendorDriver, Mapped, Node, UserFenceWait, WaitEnd};
use ftlproxy_thread_join::join;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Compare, QueueId, SessionEvent, Watch, WatchId};

use crate::file_readiness::FileReadiness;
use crate::{BannedQueues, query_queue_banned};

static QUEUE_WATCH_WORD: AtomicU64 = AtomicU64::new(0);

const NEVER: Condition = Condition {
    value: 0,
    mask: 0,
    compare: Compare::NotEqual,
};

pub(crate) struct Watches<V> {
    vendor: V,
    node: Arc<dyn Node>,
    events: Events,
    banned: BannedQueues,
    running: HashMap<WatchId, Running>,
    fired: Sender<WatchId>,
    ended: Receiver<WatchId>,
}

struct Running {
    waiting: Waiting,
    stop: Sender<()>,
    thread: JoinHandle<()>,
}

/// What the thread of a watch waits for.
#[derive(Clone)]
enum Waiting {
    /// A fence wait, which compares a `u64` of memory.
    Fence(Arc<dyn UserFenceWait>),
    /// A read of a host file finding data.
    File(Arc<FileReadiness>),
}

impl Waiting {
    fn arm(&self) {
        match self {
            Waiting::Fence(fence) => fence.arm(),
            Waiting::File(_) => {}
        }
    }

    fn disarm(&self) {
        match self {
            Waiting::Fence(fence) => fence.disarm(),
            Waiting::File(file) => file.disarm(),
        }
    }

    /// # Safety
    ///
    /// The `u64` that a fence wait compares must remain readable for as long as the wait runs.
    unsafe fn wait(&self, node: &dyn Node) -> WaitEnd {
        match self {
            // SAFETY: the caller keeps the `u64` readable.
            Waiting::Fence(fence) => unsafe { fence.wait(node) },
            Waiting::File(file) => file.wait(),
        }
    }
}

impl<V: HostVendorDriver> Watches<V> {
    pub(crate) fn new(
        vendor: V,
        node: Arc<dyn Node>,
        events: Events,
        banned: BannedQueues,
    ) -> Watches<V> {
        let (fired, ended) = mpsc::channel();
        Watches {
            vendor,
            node,
            events,
            banned,
            running: HashMap::new(),
            fired,
            ended,
        }
    }

    pub(crate) fn start(
        &mut self,
        watch: Watch,
        queue: Option<(QueueId, u32)>,
        mapping: Arc<dyn Mapped>,
        size: u64,
    ) -> Result<(), Errno> {
        if !Watch::fits(watch.offset, size) {
            return Err(Errno::EINVAL);
        }
        let offset = usize::try_from(watch.offset).map_err(|_| Errno::EINVAL)?;
        let condition = Condition {
            value: watch.value,
            mask: watch.mask,
            compare: watch.compare,
        };
        let addr = mapping.address(offset);
        let host_handle = queue.map(|(_, handle)| handle);
        let waiting = self.vendor.user_fence_wait(addr, condition, host_handle)?;
        self.spawn(watch.watch, Waiting::Fence(waiting), Some(mapping), queue)
    }

    pub(crate) fn start_queue(
        &mut self,
        watch: WatchId,
        queue: QueueId,
        host_handle: u32,
    ) -> Result<(), CallError> {
        let addr = QUEUE_WATCH_WORD.as_ptr().addr() as u64;
        let waiting = self
            .vendor
            .user_fence_wait(addr, NEVER, Some(host_handle))?;
        loop {
            // SAFETY: the wait is on the static `u64`. It is disarmed, so it looks once.
            match unsafe { waiting.wait(&*self.node) } {
                WaitEnd::Woken => {}
                WaitEnd::Disarmed | WaitEnd::Met => break,
                WaitEnd::QueueEnded(errno) => {
                    if !self.banned.is_banned(queue) {
                        let banned = query_queue_banned(
                            |node, handle| self.vendor.queue_banned(node, handle),
                            &*self.node,
                            host_handle,
                        )
                        .map_err(|_| CallError::Lost)?;
                        if banned {
                            self.banned.emit_if_open(queue, &self.events);
                        }
                    }
                    return Err(CallError::Refused(errno));
                }
                WaitEnd::Failed(errno) => return Err(CallError::Refused(errno)),
            }
        }
        self.spawn(
            watch,
            Waiting::Fence(waiting),
            None,
            Some((queue, host_handle)),
        )
        .map_err(CallError::Refused)
    }

    pub(crate) fn start_file(&mut self, watch: WatchId, file: Arc<File>) -> Result<(), Errno> {
        self.join_ended();
        if self.running.values().any(Running::waits_for_file) {
            return Err(Errno::EBUSY);
        }
        let readiness = Arc::new(FileReadiness::new(file)?);
        self.spawn(watch, Waiting::File(readiness), None, None)
    }

    fn spawn(
        &mut self,
        id: WatchId,
        waiting: Waiting,
        mapping: Option<Arc<dyn Mapped>>,
        queue: Option<(QueueId, u32)>,
    ) -> Result<(), Errno> {
        self.join_ended();
        if self.running.contains_key(&id) {
            return Err(Errno::EBUSY);
        }
        let (stop, stopped) = mpsc::channel();
        let (node, events, fired) = (self.node.clone(), self.events.clone(), self.fired.clone());
        let (vendor, banned) = (self.vendor, self.banned.clone());
        let shared = waiting.clone();
        let thread = thread::Builder::new()
            .name(format!("watch {}", id.0))
            .spawn(move || {
                let _mapping = mapping;
                if let Some(outcome) = wait(&*node, &shared, &stopped) {
                    let result = match outcome {
                        WatchResult::Met => Ok(()),
                        WatchResult::QueueEnded(errno) => {
                            if let Some((queue, host_handle)) = queue
                                && !banned.is_banned(queue)
                            {
                                match query_queue_banned(
                                    |node, handle| vendor.queue_banned(node, handle),
                                    &*node,
                                    host_handle,
                                ) {
                                    Ok(true) => banned.emit_if_open(queue, &events),
                                    Ok(false) => {}
                                    Err(probe_err) => {
                                        let _session_ended = fired.send(id);
                                        events(SessionEvent::Lost(probe_err));
                                        return;
                                    }
                                }
                            }
                            Err(errno)
                        }
                        WatchResult::Failed(errno) => Err(errno),
                    };
                    let _session_ended = fired.send(id);
                    events(SessionEvent::WatchFired { watch: id, result });
                }
            })
            .map_err(|_| Errno::ENOMEM)?;
        let running = Running {
            waiting,
            stop,
            thread,
        };
        let _none_for_a_new_id = self.running.insert(id, running);
        Ok(())
    }

    fn join_ended(&mut self) {
        while let Ok(ended) = self.ended.try_recv() {
            if let Some(running) = self.running.remove(&ended) {
                join(running.thread);
            }
        }
    }

    pub(crate) fn cancel(&mut self, watch: WatchId) -> Result<(), Errno> {
        self.running
            .remove(&watch)
            .map_or(Ok(()), |running| running.stop(&*self.node))
    }
}

impl<V> Drop for Watches<V> {
    fn drop(&mut self) {
        for (_, running) in self.running.drain() {
            if let Err(errno) = running.stop(&*self.node) {
                (self.events)(SessionEvent::Lost(errno));
            }
        }
    }
}

impl Running {
    fn waits_for_file(&self) -> bool {
        matches!(self.waiting, Waiting::File(_))
    }

    fn stop(self, node: &dyn Node) -> Result<(), Errno> {
        drop(self.stop);
        atomic::fence(Ordering::SeqCst);
        self.waiting.disarm();
        node.interrupt(self.thread.as_pthread_t())?;
        join(self.thread);
        Ok(())
    }
}

enum WatchResult {
    Met,
    QueueEnded(Errno),
    Failed(Errno),
}

fn wait(node: &dyn Node, waiting: &Waiting, stopped: &Receiver<()>) -> Option<WatchResult> {
    loop {
        waiting.arm();
        atomic::fence(Ordering::SeqCst);
        if stopped.try_recv() != Err(TryRecvError::Empty) {
            return None;
        }
        // SAFETY: a fence wait compares a `u64` of the mapping that the thread owns, or the static
        // one.
        match unsafe { waiting.wait(node) } {
            WaitEnd::Woken | WaitEnd::Disarmed => {}
            WaitEnd::Met => return Some(WatchResult::Met),
            WaitEnd::QueueEnded(errno) => return Some(WatchResult::QueueEnded(errno)),
            WaitEnd::Failed(errno) => return Some(WatchResult::Failed(errno)),
        }
    }
}
