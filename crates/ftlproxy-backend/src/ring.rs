// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, RwLockReadGuard, RwLockWriteGuard};

use ftlproxy_mutex_lock::lock;
use vhost_user_backend::{VringRwLock, VringState, VringStateGuard, VringStateMutGuard, VringT};
use virtio_queue::{Error as QueueError, Queue, QueueT};
use vm_memory::{GuestMemoryAtomic, GuestMemoryMmap};

type Memory = GuestMemoryAtomic<GuestMemoryMmap>;

#[derive(Clone)]
pub(crate) struct Ring {
    vring: VringRwLock,
    stop: Arc<Mutex<Stop>>,
    failed_kick: Arc<Mutex<Option<io::Error>>>,
}

#[derive(Default)]
struct Stop {
    count: u64,
    at: Option<Position>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StopNumber(u64);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Position {
    descriptor_table: u64,
    available_ring: u64,
    used_ring: u64,
    next_available: u16,
    next_used: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    Settled,
    Stopped(StopNumber),
    Continues(StopNumber),
    Moved(StopNumber),
}

impl Start {
    pub(crate) fn stop(self) -> Option<StopNumber> {
        match self {
            Start::Settled => None,
            Start::Stopped(stop) | Start::Continues(stop) | Start::Moved(stop) => Some(stop),
        }
    }
}

impl Position {
    fn of(queue: &Queue) -> Position {
        Position {
            descriptor_table: queue.desc_table(),
            available_ring: queue.avail_ring(),
            used_ring: queue.used_ring(),
            next_available: queue.next_avail(),
            next_used: queue.next_used(),
        }
    }
}

impl Ring {
    pub(crate) fn running(&self) -> Option<RwLockWriteGuard<'_, VringState<Memory>>> {
        let vring = self.vring.get_mut();
        let started = vring.get_queue().ready() && vring.is_enabled();
        (started && lock(&self.stop).at.is_none()).then_some(vring)
    }

    pub(crate) fn stops_if_started(&self) -> Option<u64> {
        let vring = self.vring.get_ref();
        let stop = lock(&self.stop);
        (vring.is_enabled() && stop.at.is_none()).then_some(stop.count)
    }

    pub(crate) fn start(&self) -> Start {
        let vring = self.vring.get_ref();
        let stop = lock(&self.stop);
        let Some(at) = stop.at else {
            return Start::Settled;
        };
        let number = StopNumber(stop.count);
        let queue = vring.get_queue();
        if queue.ready() && at == Position::of(queue) {
            Start::Continues(number)
        } else if queue.ready() || vring.is_enabled() {
            Start::Moved(number)
        } else {
            Start::Stopped(number)
        }
    }

    pub(crate) fn settle(&self, stop: StopNumber) {
        let _vring = self.vring.get_mut();
        let mut stops = lock(&self.stop);
        if StopNumber(stops.count) == stop {
            stops.at = None;
        }
    }

    pub(crate) fn failed_kick(&self) -> Option<io::Error> {
        lock(&self.failed_kick).take()
    }
}

impl<'a> VringStateGuard<'a, Memory> for Ring {
    type G = RwLockReadGuard<'a, VringState<Memory>>;
}

impl<'a> VringStateMutGuard<'a, Memory> for Ring {
    type G = RwLockWriteGuard<'a, VringState<Memory>>;
}

impl VringT<Memory> for Ring {
    fn new(memory: Memory, max_queue_size: u16) -> Result<Self, QueueError> {
        Ok(Ring {
            vring: VringRwLock::new(memory, max_queue_size)?,
            stop: Arc::default(),
            failed_kick: Arc::default(),
        })
    }

    fn get_ref(&self) -> RwLockReadGuard<'_, VringState<Memory>> {
        self.vring.get_ref()
    }

    fn get_mut(&self) -> RwLockWriteGuard<'_, VringState<Memory>> {
        self.vring.get_mut()
    }

    fn add_used(&self, head: u16, len: u32) -> Result<(), QueueError> {
        self.vring.add_used(head, len)
    }

    fn signal_used_queue(&self) -> io::Result<()> {
        self.vring.signal_used_queue()
    }

    fn enable_notification(&self) -> Result<bool, QueueError> {
        self.vring.enable_notification()
    }

    fn disable_notification(&self) -> Result<(), QueueError> {
        self.vring.disable_notification()
    }

    fn needs_notification(&self) -> Result<bool, QueueError> {
        self.vring.needs_notification()
    }

    fn set_enabled(&self, enabled: bool) {
        self.vring.set_enabled(enabled);
    }

    fn set_queue_info(
        &self,
        descriptors: u64,
        available: u64,
        used: u64,
    ) -> Result<(), QueueError> {
        self.vring.set_queue_info(descriptors, available, used)
    }

    fn queue_next_avail(&self) -> u16 {
        self.vring.queue_next_avail()
    }

    fn set_queue_next_avail(&self, base: u16) {
        self.vring.set_queue_next_avail(base);
    }

    fn set_queue_next_used(&self, index: u16) {
        self.vring.set_queue_next_used(index);
    }

    fn queue_used_idx(&self) -> Result<u16, QueueError> {
        self.vring.queue_used_idx()
    }

    fn set_queue_size(&self, size: u16) {
        self.vring.set_queue_size(size);
    }

    fn set_queue_event_idx(&self, enabled: bool) {
        self.vring.set_queue_event_idx(enabled);
    }

    fn set_queue_ready(&self, ready: bool) {
        let mut vring = self.vring.get_mut();
        if !ready {
            let mut stop = lock(&self.stop);
            stop.count += 1;
            stop.at = stop.at.or(Some(Position::of(vring.get_queue())));
        }
        vring.get_queue_mut().set_ready(ready);
    }

    fn set_kick(&self, kick: Option<File>) {
        if let Some(kick) = &kick {
            match (&*kick).write_all(&1u64.to_ne_bytes()) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                written => *lock(&self.failed_kick) = written.err(),
            }
        }
        self.vring.set_kick(kick);
    }

    fn read_kick(&self) -> io::Result<bool> {
        self.vring.read_kick()
    }

    fn set_call(&self, call: Option<File>) {
        self.vring.set_call(call);
    }

    fn set_err(&self, err: Option<File>) {
        self.vring.set_err(err);
    }
}
