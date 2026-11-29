// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::mem;
use std::num::NonZeroU64;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use ftlproxy_backend_region::{Frontend, KernelVhost, MaxMemRegionsError, Queues, Region, Run};
use ftlproxy_log::Log;
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Source;
use ftlproxy_wire::pages::PAGE_SIZE;
use ftlproxy_wire::{Errno, SessionObject};
use vm_memory::{
    FileOffset, GuestAddress, GuestMemoryBackend, GuestMemoryMmap, GuestMemoryRegion,
    GuestRegionMmap,
};

pub const BASE: u64 = 1 << 40;

#[derive(Debug, PartialEq, Eq)]
pub enum Seen {
    Map(u64, u64),
    Unmap(u64, u64),
    Release(SessionObject),
}

#[derive(Default)]
pub struct Fake {
    region: OnceLock<Weak<Region>>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    seen: Vec<Seen>,
    memory: Arc<GuestMemoryMmap>,
    mapped: BTreeMap<u64, File>,
    ram: u64,
    refuse: usize,
    hold: bool,
    held_map_answer: Option<Receiver<()>>,
}

pub struct HeldAnswer(SyncSender<()>);

#[derive(Default)]
pub struct FakeKernelVhost(Mutex<KernelVhostState>);

#[derive(Default)]
struct KernelVhostState {
    max_mem_regions: Option<u16>,
    fail_next_read: bool,
}

impl Fake {
    pub fn commit(&self) {
        let mut state = self.lock();
        state.hold = false;
        let memory = state.memory.clone();
        drop(state);
        let _ram = self.region().update(memory);
    }

    pub fn hold_table(&self) {
        self.lock().hold = true;
    }

    pub fn hold_next_map_answer(&self) -> HeldAnswer {
        let (release, released) = mpsc::sync_channel(0);
        self.lock().held_map_answer = Some(released);
        HeldAnswer(release)
    }

    pub fn refuse_next(&self, count: usize) {
        self.lock().refuse = count;
    }

    /// # Panics
    ///
    /// Panics if a mapping of the fake is not in its memory table.
    pub fn drop_mappings(&self) {
        let mut state = self.lock();
        let mut memory = (*state.memory).clone();
        for &offset in state.mapped.keys() {
            let base = GuestAddress(BASE + offset);
            let len = memory.find_region(base).unwrap().len();
            memory = memory.remove_region(base, len).unwrap().0;
        }
        state.memory = Arc::new(memory);
        state.mapped.clear();
        drop(state);
        self.changed_table();
    }

    /// # Panics
    ///
    /// Panics if a range cannot be added to the memory table.
    pub fn add_ram(&self, count: u64) {
        let mut state = self.lock();
        for _ in 0..count {
            let addr = GuestAddress(state.ram * PAGE_SIZE as u64);
            let range = GuestRegionMmap::from_range(addr, PAGE_SIZE, None).unwrap();
            state.memory = Arc::new(state.memory.insert_region(Arc::new(range)).unwrap());
            state.ram += 1;
        }
        drop(state);
        self.commit();
    }

    pub fn release(&self, object: SessionObject) {
        self.saw(Seen::Release(object));
    }

    pub fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut self.lock().seen)
    }

    pub fn wait_seen(&self, count: usize) {
        let state = self.lock();
        let state = (self.changed)
            .wait_while(state, |state| state.seen.len() < count)
            .unwrap_or_else(PoisonError::into_inner);
        drop(state);
    }

    pub fn memory(&self) -> Arc<GuestMemoryMmap> {
        self.lock().memory.clone()
    }

    /// # Panics
    ///
    /// Panics if there is no mapping at `offset`, or its file cannot be duplicated.
    pub fn mapped_file(&self, offset: u64) -> File {
        self.lock().mapped[&offset].try_clone().unwrap()
    }

    fn saw(&self, seen: Seen) {
        self.lock().seen.push(seen);
        self.changed.notify_all();
    }

    fn changed_table(&self) {
        if !self.lock().hold {
            self.commit();
        }
    }

    fn region(&self) -> Arc<Region> {
        self.region.get().unwrap().upgrade().unwrap()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }
}

impl Frontend for Fake {
    fn map(&self, offset: u64, len: u64, source: &Source<'_>) -> io::Result<()> {
        let mut state = self.lock();
        state.refused()?;
        let file = FileOffset::new(source.file.try_clone()?, source.offset);
        let range = GuestRegionMmap::from_range(
            GuestAddress(BASE + offset),
            usize::try_from(len).unwrap(),
            Some(file),
        )
        .map_err(io::Error::other)?;
        state.memory = Arc::new(state.memory.insert_region(Arc::new(range)).unwrap());
        let _none_mapped_there = state.mapped.insert(offset, source.file.try_clone()?);
        drop(state);
        self.saw(Seen::Map(offset, len));
        self.changed_table();
        let held = self.lock().held_map_answer.take();
        if let Some(released) = held {
            let _released_or_dropped = released.recv();
        }
        Ok(())
    }

    fn unmap(&self, offset: u64, len: u64) -> io::Result<()> {
        let mut state = self.lock();
        state.refused()?;
        let (memory, _) = state
            .memory
            .remove_region(GuestAddress(BASE + offset), len)
            .map_err(io::Error::other)?;
        state.memory = Arc::new(memory);
        drop(state.mapped.remove(&offset));
        drop(state);
        self.saw(Seen::Unmap(offset, len));
        self.changed_table();
        Ok(())
    }
}

impl HeldAnswer {
    /// # Panics
    ///
    /// Panics if the fake is gone before it took the hold.
    pub fn release(self) {
        self.0
            .send(())
            .expect("the fake takes the hold of its next map");
    }
}

impl FakeKernelVhost {
    pub fn load(&self, max_mem_regions: u16) {
        lock(&self.0).max_mem_regions = Some(max_mem_regions);
    }

    pub fn fail_next_read(&self) {
        lock(&self.0).fail_next_read = true;
    }
}

impl KernelVhost for FakeKernelVhost {
    fn max_mem_regions(&self) -> Result<Option<u16>, MaxMemRegionsError> {
        let mut state = lock(&self.0);
        if mem::take(&mut state.fail_next_read) {
            return Err(MaxMemRegionsError::Read(io::Error::other("unreadable")));
        }
        Ok(state.max_mem_regions)
    }
}

pub struct Running<F>(pub F);

impl<F: Fn(SessionObject) + Send> Queues for Running<F> {
    fn release(&self, object: SessionObject) {
        (self.0)(object);
    }

    fn wait_running(&self) -> Result<Run, Errno> {
        Ok(Run(0))
    }
}

impl State {
    fn refused(&mut self) -> io::Result<()> {
        if self.refuse == 0 {
            return Ok(());
        }
        self.refuse -= 1;
        Err(io::Error::other("refused"))
    }
}

/// # Panics
///
/// Panics if `size` is zero.
pub fn region(
    size: u64,
    page: NonZeroU64,
    log: &Arc<Log>,
    kernel_vhost: Arc<dyn KernelVhost>,
) -> (Arc<Region>, Arc<Fake>) {
    let size = size.try_into().unwrap();
    let region = Arc::new(Region::new(size, page, log.clone(), kernel_vhost));
    let fake = Arc::new(Fake::default());
    fake.region.set(Arc::downgrade(&region)).unwrap();
    region.connect(fake.clone());
    (region, fake)
}
