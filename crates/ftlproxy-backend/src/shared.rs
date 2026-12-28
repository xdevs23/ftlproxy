// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Display;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use ftlproxy_log::{Event as LogEvent, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{SessionId, SessionIds};
use virtio_queue::DescriptorChain;
use vm_memory::{GuestAddressSpace, GuestMemoryAtomic, GuestMemoryLoadGuard, GuestMemoryMmap};

use crate::delivery::Outgoing;
use crate::hello::UnsentAnswer;
use crate::session::Message;

#[derive(Default)]
pub(crate) struct Sessions {
    pub(crate) open: HashMap<SessionId, Arc<Sender<Message>>>,
    pub(crate) ids: SessionIds,
    pub(crate) threads: Vec<JoinHandle<()>>,
}

pub(crate) struct Shared {
    pub(crate) sessions: Mutex<Sessions>,
    pub(crate) memory: Mutex<GuestMemoryAtomic<GuestMemoryMmap>>,
    pub(crate) ram: Mutex<GuestMemoryAtomic<GuestMemoryMmap>>,
    pub(crate) pending: Mutex<VecDeque<Vec<u8>>>,
    pub(crate) waiting_replies: Mutex<Vec<Outgoing>>,
    pub(crate) waiting_answers: Mutex<Vec<UnsentAnswer>>,
    pub(crate) started: Condvar,
    pub(crate) generation: AtomicU64,
    pub(crate) held: Mutex<HashSet<SessionId>>,
    pub(crate) confirmed: Condvar,
    pub(crate) log: Arc<Log>,
}

pub(crate) type Chain = DescriptorChain<GuestMemoryLoadGuard<GuestMemoryMmap>>;

impl Shared {
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(crate) fn confirm(&self, session: SessionId) {
        let _newly_confirmed = lock(&self.held).insert(session);
        self.confirmed.notify_all();
    }

    pub(crate) fn memory(&self) -> GuestMemoryLoadGuard<GuestMemoryMmap> {
        lock(&self.memory).memory()
    }

    pub(crate) fn ram(&self) -> GuestMemoryLoadGuard<GuestMemoryMmap> {
        lock(&self.ram).memory()
    }

    pub(crate) fn report(&self, error: impl Display) {
        let error = error.to_string();
        self.log.write(LogEvent::RequestFailed { error });
    }
}
