// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::os::unix::thread::JoinHandleExt;
use std::sync::Arc;
use std::sync::atomic::{self, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};

use ftlproxy_core::driver::Condition;
use ftlproxy_executor::Events;
use ftlproxy_host_driver::{HostVendorDriver, Mapped, Node, UserFenceWait, WaitEnd};
use ftlproxy_thread_join::join;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Compare, SessionEvent, Watch, WatchId};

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
    running: HashMap<WatchId, Running>,
    fired: Sender<WatchId>,
    ended: Receiver<WatchId>,
}

struct Running {
    waiting: Arc<dyn UserFenceWait>,
    stop: Sender<()>,
    thread: JoinHandle<()>,
}

impl<V: HostVendorDriver> Watches<V> {
    pub(crate) fn new(vendor: V, node: Arc<dyn Node>, events: Events) -> Watches<V> {
        let (fired, ended) = mpsc::channel();
        Watches {
            vendor,
            node,
            events,
            running: HashMap::new(),
            fired,
            ended,
        }
    }

    pub(crate) fn start(
        &mut self,
        watch: Watch,
        queue: Option<u32>,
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
        let waiting = self.vendor.user_fence_wait(addr, condition, queue)?;
        self.spawn(watch.watch, waiting, Some(mapping))
    }

    pub(crate) fn start_queue(&mut self, watch: WatchId, queue: u32) -> Result<(), Errno> {
        let addr = QUEUE_WATCH_WORD.as_ptr().addr() as u64;
        let waiting = self.vendor.user_fence_wait(addr, NEVER, Some(queue))?;
        loop {
            // SAFETY: the wait is on the static `u64`. It is disarmed, so it looks once.
            match unsafe { waiting.wait(&*self.node) } {
                WaitEnd::Woken => {}
                WaitEnd::Disarmed | WaitEnd::Met => break,
                WaitEnd::QueueEnded(errno) | WaitEnd::Failed(errno) => return Err(errno),
            }
        }
        self.spawn(watch, waiting, None)
    }

    fn spawn(
        &mut self,
        id: WatchId,
        waiting: Arc<dyn UserFenceWait>,
        mapping: Option<Arc<dyn Mapped>>,
    ) -> Result<(), Errno> {
        while let Ok(ended) = self.ended.try_recv() {
            if let Some(running) = self.running.remove(&ended) {
                join(running.thread);
            }
        }
        if self.running.contains_key(&id) {
            return Err(Errno::EBUSY);
        }
        let (stop, stopped) = mpsc::channel();
        let (node, events, fired) = (self.node.clone(), self.events.clone(), self.fired.clone());
        let shared = waiting.clone();
        let thread = thread::Builder::new()
            .name(format!("watch {}", id.0))
            .spawn(move || {
                let _mapping = mapping;
                if let Some(result) = wait(&*node, &*shared, &stopped) {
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
    fn stop(self, node: &dyn Node) -> Result<(), Errno> {
        drop(self.stop);
        atomic::fence(Ordering::SeqCst);
        self.waiting.disarm();
        node.interrupt(self.thread.as_pthread_t())?;
        join(self.thread);
        Ok(())
    }
}

fn wait(
    node: &dyn Node,
    waiting: &dyn UserFenceWait,
    stopped: &Receiver<()>,
) -> Option<Result<(), Errno>> {
    loop {
        waiting.arm();
        atomic::fence(Ordering::SeqCst);
        if stopped.try_recv() != Err(TryRecvError::Empty) {
            return None;
        }
        // SAFETY: the wait is on a `u64` of the mapping that the thread owns, or on the static
        // one.
        match unsafe { waiting.wait(node) } {
            WaitEnd::Woken | WaitEnd::Disarmed => {}
            WaitEnd::Met => return Some(Ok(())),
            WaitEnd::QueueEnded(errno) | WaitEnd::Failed(errno) => return Some(Err(errno)),
        }
    }
}
