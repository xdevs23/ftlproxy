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
    table: TableContent,
    memory: Arc<GuestMemoryMmap>,
    mapped: BTreeMap<u64, File>,
    ram: u64,
    refuse: usize,
    held_map_answer: Option<Hold>,
    held_unmap_answer: Option<Hold>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum TableContent {
    #[default]
    Ram,
    RamAndMappings,
}

pub struct HeldAnswer {
    reached: Receiver<()>,
    release: SyncSender<()>,
}

struct Hold {
    reached: SyncSender<()>,
    release: Receiver<()>,
}

#[derive(Default)]
pub struct FakeKernelVhost(Mutex<KernelVhostState>);

#[derive(Default)]
struct KernelVhostState {
    max_mem_regions: Option<u16>,
    fail_next_read: bool,
}

impl Fake {
    pub fn list_mappings_in_memory_table(&self) {
        self.lock().table = TableContent::RamAndMappings;
    }

    pub fn hold_next_map_answer(&self) -> HeldAnswer {
        let (answer, hold) = HeldAnswer::new();
        self.lock().held_map_answer = Some(hold);
        answer
    }

    pub fn hold_next_unmap_answer(&self) -> HeldAnswer {
        let (answer, hold) = HeldAnswer::new();
        self.lock().held_unmap_answer = Some(hold);
        answer
    }

    pub fn refuse_next(&self, count: usize) {
        self.lock().refuse = count;
    }

    /// # Panics
    ///
    /// Panics if the fake lists its mappings in its memory table and a mapping is missing from it.
    pub fn drop_mappings(&self) {
        let mut state = self.lock();
        if state.lists_mappings() {
            let mut memory = (*state.memory).clone();
            for &offset in state.mapped.keys() {
                let base = GuestAddress(BASE + offset);
                let len = memory.find_region(base).unwrap().len();
                memory = memory.remove_region(base, len).unwrap().0;
            }
            state.memory = Arc::new(memory);
        }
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

    fn commit(&self) {
        let memory = self.lock().memory.clone();
        let _ram = self.region().update(memory);
    }

    fn changed_table(&self) {
        if self.lock().lists_mappings() {
            self.commit();
        }
    }

    fn add_mapping(&self, offset: u64, len: u64, source: &Source) -> io::Result<()> {
        let mut state = self.lock();
        state.refused()?;
        if state.lists_mappings() {
            let file = FileOffset::new(source.file.try_clone()?, source.offset);
            let range = GuestRegionMmap::from_range(
                GuestAddress(BASE + offset),
                usize::try_from(len).unwrap(),
                Some(file),
            )
            .map_err(io::Error::other)?;
            state.memory = Arc::new(state.memory.insert_region(Arc::new(range)).unwrap());
        }
        let _none_mapped_there = state.mapped.insert(offset, source.file.try_clone()?);
        drop(state);
        self.saw(Seen::Map(offset, len));
        self.changed_table();
        Ok(())
    }

    fn remove_mapping(&self, offset: u64, len: u64) -> io::Result<()> {
        let mut state = self.lock();
        state.refused()?;
        if state.mapped.remove(&offset).is_none() {
            return Err(io::Error::other("nothing is mapped there"));
        }
        if state.lists_mappings() {
            let (memory, _) = state
                .memory
                .remove_region(GuestAddress(BASE + offset), len)
                .map_err(io::Error::other)?;
            state.memory = Arc::new(memory);
        }
        drop(state);
        self.saw(Seen::Unmap(offset, len));
        self.changed_table();
        Ok(())
    }

    fn hold(&self, take: impl FnOnce(&mut State) -> Option<Hold>) {
        let held = take(&mut self.lock());
        if let Some(hold) = held {
            hold.wait();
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
    fn map(&self, offset: u64, len: u64, source: &Source) -> io::Result<()> {
        let mapped = self.add_mapping(offset, len, source);
        self.hold(|state| state.held_map_answer.take());
        mapped
    }

    fn unmap(&self, offset: u64, len: u64) -> io::Result<()> {
        let unmapped = self.remove_mapping(offset, len);
        self.hold(|state| state.held_unmap_answer.take());
        unmapped
    }
}

impl HeldAnswer {
    fn new() -> (HeldAnswer, Hold) {
        let (reach, reached) = mpsc::sync_channel(1);
        let (release, released) = mpsc::sync_channel(0);
        let answer = HeldAnswer { reached, release };
        let hold = Hold {
            reached: reach,
            release: released,
        };
        (answer, hold)
    }

    /// # Panics
    ///
    /// Panics if the fake is gone before it held the answer.
    pub fn wait_reached(&self) {
        self.reached
            .recv()
            .expect("the fake holds the answer of its next message");
    }

    /// # Panics
    ///
    /// Panics if the fake is gone before it took the hold.
    pub fn release(self) {
        self.release
            .send(())
            .expect("the fake takes the hold of its next message");
    }
}

impl Hold {
    fn wait(self) {
        if self.reached.send(()).is_ok() {
            self.release.recv().unwrap_or(());
        }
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
    fn lists_mappings(&self) -> bool {
        self.table == TableContent::RamAndMappings
    }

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
