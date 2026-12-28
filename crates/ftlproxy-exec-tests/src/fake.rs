// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd, IntoRawFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_exec_local::NodeFile;
use ftlproxy_host_driver::{DeviceFile, Mapped, Node};
use ftlproxy_mutex_lock::lock;
use ftlproxy_uapi::drm::{
    DRM_IOCTL_GEM_CLOSE, DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_DESTROY,
    DRM_IOCTL_SYNCOBJ_EVENTFD, DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE, DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD,
    DRM_IOCTL_SYNCOBJ_QUERY, DRM_IOCTL_SYNCOBJ_SIGNAL, DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL,
    DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT, DRM_IOCTL_SYNCOBJ_TRANSFER, DrmSyncobjArray, DrmSyncobjCreate,
    DrmSyncobjDestroy, DrmSyncobjEventfd, DrmSyncobjHandle, DrmSyncobjTimelineArray,
    DrmSyncobjTimelineWait, DrmSyncobjTransfer,
};
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_DEVICE_QUERY, DRM_IOCTL_XE_EXEC, DRM_IOCTL_XE_EXEC_QUEUE_CREATE,
    DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY, DRM_IOCTL_XE_GEM_CREATE,
    DRM_IOCTL_XE_GEM_MMAP_OFFSET, DRM_IOCTL_XE_VM_BIND, DRM_IOCTL_XE_VM_CREATE,
    DRM_IOCTL_XE_VM_DESTROY, DRM_IOCTL_XE_WAIT_USER_FENCE, DRM_XE_ENGINE_CLASS_COPY,
    DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN, DRM_XE_SYNC_FLAG_SIGNAL, DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ,
    DRM_XE_SYNC_TYPE_USER_FENCE, DRM_XE_VM_BIND_FLAG_READONLY, DRM_XE_VM_BIND_OP_MAP,
    DRM_XE_VM_BIND_OP_MAP_USERPTR, DrmXeEngineClassInstance, DrmXeExec, DrmXeExecQueueCreate,
    DrmXeExecQueueDestroy, DrmXeExecQueueGetProperty, DrmXeGemCreate, DrmXeGemMmapOffset,
    DrmXeSync, DrmXeVmBind, DrmXeVmBindOp, DrmXeVmCreate, DrmXeVmDestroy, DrmXeWaitUserFence,
};
use ftlproxy_wire::Errno;
use ftlproxy_xe::wait::condition;
use ftlproxy_xe_host::commands::{
    MEM_COPY, MEM_COPY_PAGE, MEM_COPY_PAGE_MODE, MI_BATCH_BUFFER_END, MI_NOOP,
};
use rustix::fs::{MemfdFlags, fstat, memfd_create};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

pub(crate) const FIRST_HANDLE: u32 = 100;

type Query = Arc<dyn Fn(u32, &mut [u8]) -> Result<(), Errno> + Send + Sync>;

pub(crate) struct FakeNode {
    query: Query,
    shared: Arc<Shared>,
    file: Arc<File>,
}

pub(crate) fn mmap_offset(handle: u32) -> u64 {
    u64::from(handle) << 32
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) last: u32,
    pub(crate) objects: HashMap<u32, Vec<u8>>,
    pub(crate) closed: Vec<u32>,
    pub(crate) bound: Vec<u32>,
    pub(crate) bind_fences: usize,
    pub(crate) syncobjs: HashMap<u32, Syncobj>,
    pub(crate) queues: Vec<u32>,
    pub(crate) reset: Vec<u32>,
    pub(crate) submitted: Vec<(u32, u64)>,
    pub(crate) waited: Vec<(u32, u64)>,
    pub(crate) eventfds: usize,
    pub(crate) eventfd_fails: Option<Errno>,
    pub(crate) exec_fails: Option<Errno>,
    pub(crate) bind_fails: Option<Errno>,
    pub(crate) skip_binds: usize,
    pub(crate) query_fails: Option<Errno>,
    pub(crate) waits: Vec<u32>,
    pub(crate) wait_fails: Vec<Errno>,
    pub(crate) timeline_waits: Vec<(u32, u64)>,
    pub(crate) timeline_wait_fails: Option<Errno>,
    queue_vms: HashMap<u32, u32>,
    pub(crate) copy_queues: Vec<u32>,
    vm_ranges: Vec<VmRange>,
    pub(crate) destroyed_vms: Vec<u32>,
    object_vms: HashMap<u32, u32>,
    pub(crate) copies: Vec<u64>,
    pub(crate) batches: usize,
    dma_bufs: HashMap<DmaBuf, u32>,
    syncobj_fds: HashMap<DmaBuf, u32>,
    pub(crate) syncobj_aliases: HashMap<u32, u32>,
    transfers: Vec<(u32, u64, u32, u64)>,
    pub(crate) exported: Vec<u32>,
}

/// A dma-buf of the stand-in, by the inode of the memfd that stands in for it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct DmaBuf {
    device: u64,
    inode: u64,
}

impl DmaBuf {
    fn of(file: BorrowedFd<'_>) -> DmaBuf {
        let stat = fstat(file).expect("the status of a file of the test");
        DmaBuf {
            device: stat.st_dev,
            inode: stat.st_ino,
        }
    }
}

struct VmRange {
    vm: u32,
    addr: u64,
    range: u64,
    target: Target,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HostRange {
    pub(crate) addr: u64,
    pub(crate) range: u64,
    pub(crate) address: u64,
    pub(crate) read_only: bool,
}

#[derive(Clone, Copy)]
enum Target {
    Object { handle: u32, offset: u64 },
    Host { address: u64, read_only: bool },
}

#[derive(Default)]
pub(crate) struct Syncobj {
    signalled: u64,
    binary_signalled: bool,
    waiting: Vec<(u64, OwnedFd)>,
}

impl FakeNode {
    pub(crate) fn new(
        query: impl Fn(u32, &mut [u8]) -> Result<(), Errno> + Send + Sync + 'static,
    ) -> FakeNode {
        FakeNode {
            query: Arc::new(query),
            shared: Arc::default(),
            file: Arc::new(tempfile::tempfile().expect("a file of the stand-in")),
        }
    }

    /// Another file of the device of the node, as a second session opens it: the files share the
    /// objects of the device and the numbers of their handles.
    pub(crate) fn sibling(&self) -> FakeNode {
        FakeNode {
            query: self.query.clone(),
            shared: self.shared.clone(),
            file: Arc::new(tempfile::tempfile().expect("a file of the stand-in")),
        }
    }

    pub(crate) fn file(&self) -> &Arc<File> {
        &self.file
    }

    pub(crate) fn without_queries() -> FakeNode {
        FakeNode::new(|_, _| Err(Errno::ENODEV))
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.shared.state)
    }

    pub(crate) fn store(&self, handle: u32, offset: usize, value: u64) {
        let mut state = self.state();
        let bytes = state.objects.get_mut(&handle).expect("an object");
        bytes[offset..offset + 8].copy_from_slice(&value.to_ne_bytes());
        self.shared.changed.notify_all();
    }

    pub(crate) fn reset(&self, queue: u32) {
        self.state().reset.push(queue);
        self.shared.changed.notify_all();
    }

    /// # Safety
    ///
    /// `wait` must point to the argument struct of a wait, which others reach as atomics only,
    /// on the bytes of an object or on a user fence that others reach as atomics only.
    unsafe fn wait(&self, wait: *mut DrmXeWaitUserFence) -> Result<(), Errno> {
        // SAFETY: the caller vouches that `wait` points to the argument struct of a wait.
        let args = unsafe { wait.read() };
        // SAFETY: the caller vouches for the struct, and taking the address of a field reads nothing.
        let timeout = unsafe { &raw mut (*wait).timeout };
        // SAFETY: the caller vouches that others reach the timeout of the struct as atomics only.
        let timeout = unsafe { AtomicI64::from_ptr(timeout) };
        let mut state = self.state();
        state.waits.push(args.exec_queue_id);
        if !state.wait_fails.is_empty() {
            return Err(state.wait_fails.remove(0));
        }
        let condition = condition(&args)?;
        let queue = args.exec_queue_id;
        if queue != 0 && !state.queues.contains(&queue) {
            return Err(Errno::ENOENT);
        }
        loop {
            // SAFETY: the caller vouches for the address.
            let value = unsafe { state.value(args.addr) };
            if condition.holds(value) {
                return Ok(());
            }
            if queue != 0 && state.reset.contains(&queue) {
                return Err(Errno::EIO);
            }
            if timeout.load(Ordering::SeqCst) == 0 {
                return Err(Errno::ETIME);
            }
            state = self.shared.changed.wait(state).unwrap();
        }
    }

    pub(crate) fn complete(&self) {
        let mut state = self.state();
        let submitted: Vec<(u32, u64)> = state.submitted.clone();
        for (handle, point) in submitted {
            state.signal_syncobj(handle, point);
        }
        self.shared.changed.notify_all();
    }

    pub(crate) fn signal_syncobj_fd(&self, fd: BorrowedFd<'_>, point: u64) {
        let mut state = self.state();
        let key = DmaBuf::of(fd);
        let root = *state.syncobj_fds.get(&key).expect("an exported syncobj fd");
        state.signal_syncobj(root, point);
        self.shared.changed.notify_all();
    }

    pub(crate) fn signal_point(&self, handle: u32, point: u64) {
        self.state().signal_syncobj(handle, point);
        self.shared.changed.notify_all();
    }

    pub(crate) fn wait_for_timeline_wait(&self, count: usize) {
        let mut state = self.state();
        while state.timeline_waits.len() < count {
            state = self.shared.changed.wait(state).unwrap();
        }
    }

    pub(crate) fn query_syncobj_fd(&self, fd: BorrowedFd<'_>) -> (u64, bool) {
        let state = self.state();
        let key = DmaBuf::of(fd);
        let root = *state.syncobj_fds.get(&key).expect("an exported syncobj fd");
        let syncobj = state.syncobjs.get(&root).expect("backing syncobj");
        (syncobj.signalled, syncobj.binary_signalled)
    }

    pub(crate) fn update<T: FromBytes + IntoBytes + Immutable + KnownLayout>(
        &self,
        args: &mut [u8],
        apply: impl FnOnce(&mut State, &mut T) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let mut s = T::read_from_bytes(args).expect("the argument struct of the command");
        apply(&mut self.state(), &mut s)?;
        args.copy_from_slice(s.as_bytes());
        Ok(())
    }
}

impl State {
    pub(crate) fn next(&mut self) -> u32 {
        self.last = self.last.max(FIRST_HANDLE - 1) + 1;
        self.last
    }

    pub(crate) fn host_ranges(&self, vm: u32) -> Vec<HostRange> {
        let host = self.vm_ranges.iter().filter(|bound| bound.vm == vm);
        host.filter_map(|bound| match bound.target {
            Target::Host { address, read_only } => Some(HostRange {
                addr: bound.addr,
                range: bound.range,
                address,
                read_only,
            }),
            Target::Object { .. } => None,
        })
        .collect()
    }

    fn object(&self, handle: u32) -> Result<&Vec<u8>, Errno> {
        self.check_open(handle)?;
        Ok(&self.objects[&handle])
    }

    fn check_open(&self, handle: u32) -> Result<(), Errno> {
        (self.objects.contains_key(&handle) && !self.closed.contains(&handle))
            .then_some(())
            .ok_or(Errno::ENOENT)
    }

    /// # Safety
    ///
    /// An address outside the objects must be that of a `u64` that others reach as atomics only.
    unsafe fn value(&self, addr: u64) -> u64 {
        let addr = usize::try_from(addr).unwrap();
        for bytes in self.objects.values() {
            let start = bytes.as_ptr().addr();
            if (start..start + bytes.len()).contains(&addr) {
                let at = addr - start;
                return u64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap());
            }
        }
        // SAFETY: the caller vouches for the address.
        unsafe { fence(addr as u64) }.load(Ordering::SeqCst)
    }

    /// # Safety
    ///
    /// The struct must point to its entries, and the batch of a queue on a copy engine must lie
    /// in a range of its VM that maps memory of the host that lives.
    unsafe fn exec(&mut self, exec: &mut DrmXeExec) -> Result<(), Errno> {
        let copies = self.copy_queues.contains(&exec.exec_queue_id);
        if copies {
            let vm = self.queue_vms[&exec.exec_queue_id];
            // SAFETY: the caller vouches for the batch.
            unsafe { self.run_batch(vm, exec.address) };
        }
        // SAFETY: the caller vouches for the pointer.
        for sync in unsafe { structs::<DrmXeSync>(exec.syncs, exec.num_syncs) } {
            let (handle, signals) = syncobj(&sync);
            match sync.type_ {
                DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ if copies && signals => {
                    let syncobj = self.syncobjs.get_mut(&handle).ok_or(Errno::ENOENT)?;
                    syncobj.signalled = syncobj.signalled.max(sync.timeline_value);
                }
                DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ => {
                    self.syncobjs
                        .contains_key(&handle)
                        .then_some(())
                        .ok_or(Errno::ENOENT)?;
                    let points = if signals {
                        &mut self.submitted
                    } else {
                        &mut self.waited
                    };
                    points.push((handle, sync.timeline_value));
                }
                DRM_XE_SYNC_TYPE_USER_FENCE => {}
                other => panic!("an exec with a sync entry of type {other}"),
            }
        }
        Ok(())
    }

    /// # Safety
    ///
    /// The struct must point to its engines, if it has any.
    unsafe fn create_queue(&mut self, create: &mut DrmXeExecQueueCreate) {
        create.exec_queue_id = self.next();
        self.queues.push(create.exec_queue_id);
        let replaced = self.queue_vms.insert(create.exec_queue_id, create.vm_id);
        assert!(replaced.is_none(), "queue {} is new", create.exec_queue_id);
        let count = u32::from(create.width) * u32::from(create.num_placements);
        let engines = match create.instances {
            0 => Vec::new(),
            // SAFETY: the caller vouches for the pointer.
            instances => unsafe { structs::<DrmXeEngineClassInstance>(instances, count) },
        };
        let copy = |engine: &DrmXeEngineClassInstance| {
            u32::from(engine.engine_class) == DRM_XE_ENGINE_CLASS_COPY
        };
        if engines.iter().any(copy) {
            self.copy_queues.push(create.exec_queue_id);
        }
    }

    /// # Safety
    ///
    /// The struct must point to its operations and its entries.
    unsafe fn bind(&mut self, bind: &mut DrmXeVmBind) -> Result<(), Errno> {
        if let Some(errno) = self.bind_fails {
            return Err(errno);
        }
        // SAFETY: the caller vouches for the pointer.
        let ops = unsafe { operations(bind) };
        for op in &ops {
            self.check(bind.vm_id, op)?;
        }
        if self.skip_binds == 0 {
            for op in ops {
                if op.obj != 0 {
                    self.bound.push(op.obj);
                }
                let (vm, addr, range) = (bind.vm_id, op.addr, op.range);
                self.vm_ranges.retain(|bound| {
                    bound.vm != vm || bound.addr + bound.range <= addr || addr + range <= bound.addr
                });
                let [offset] = op.anon_1.bindgen_union_field;
                let target = match op.op {
                    DRM_XE_VM_BIND_OP_MAP => Target::Object {
                        handle: op.obj,
                        offset,
                    },
                    DRM_XE_VM_BIND_OP_MAP_USERPTR => Target::Host {
                        address: offset,
                        read_only: op.flags & DRM_XE_VM_BIND_FLAG_READONLY != 0,
                    },
                    _ => continue,
                };
                let bound = VmRange {
                    vm,
                    addr,
                    range,
                    target,
                };
                self.vm_ranges.push(bound);
            }
        } else {
            self.skip_binds -= 1;
        }
        // SAFETY: the caller vouches for the pointer.
        for sync in unsafe { structs::<DrmXeSync>(bind.syncs, bind.num_syncs) } {
            match sync.type_ {
                DRM_XE_SYNC_TYPE_USER_FENCE => {
                    let [addr] = sync.anon_1.bindgen_union_field;
                    // SAFETY: the user fence of a bind is one of the host, which it accesses as an
                    // atomic.
                    unsafe { fence(addr) }.store(sync.timeline_value, Ordering::SeqCst);
                    self.bind_fences += 1;
                }
                DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ => {
                    let (handle, signals) = syncobj(&sync);
                    self.syncobjs
                        .contains_key(&handle)
                        .then_some(())
                        .ok_or(Errno::ENOENT)?;
                    let points = if signals {
                        &mut self.submitted
                    } else {
                        &mut self.waited
                    };
                    points.push((handle, sync.timeline_value));
                }
                other => panic!("a bind with a sync entry of type {other}"),
            }
        }
        Ok(())
    }

    fn check(&self, vm: u32, op: &DrmXeVmBindOp) -> Result<(), Errno> {
        const PAGE: u64 = 4096;
        let [offset] = op.anon_1.bindgen_union_field;
        let unaligned = [offset, op.addr, op.range]
            .iter()
            .any(|value| value % PAGE != 0);
        if unaligned || op.range == 0 {
            return Err(Errno::EINVAL);
        }
        if op.obj == 0 {
            return Ok(());
        }
        let size = self.object(op.obj)?.len() as u64;
        let foreign = self
            .object_vms
            .get(&op.obj)
            .is_some_and(|owner| *owner != vm);
        if offset.checked_add(op.range).is_none_or(|end| end > size) || foreign {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }

    /// # Safety
    ///
    /// The ranges of the VM in host memory that the batch copies from and to must map memory
    /// that lives.
    unsafe fn run_batch(&mut self, vm: u32, address: u64) {
        self.batches += 1;
        let mut at = address;
        loop {
            // SAFETY: the caller vouches for the memory.
            let dwords = unsafe { self.read(vm, at, 4) };
            match u32::from_ne_bytes(dwords.try_into().unwrap()) {
                MI_BATCH_BUFFER_END => return,
                MI_NOOP => at += 4,
                first => {
                    // SAFETY: as above.
                    let command = unsafe { self.read(vm, at, 40) };
                    let [
                        _,
                        width,
                        _,
                        src_pitch,
                        dst_pitch,
                        src_low,
                        src_high,
                        dst_low,
                        dst_high,
                        _,
                    ] = <[u32; 10]>::read_from_bytes(&command).unwrap();
                    assert_eq!(
                        first & !MEM_COPY_PAGE_MODE,
                        MEM_COPY,
                        "a command {first:#x}"
                    );
                    assert!(width < 0xffff, "a width of {width:#x} less one");
                    let address = |low: u32, high: u32| u64::from(low) | (u64::from(high) << 32);
                    let (src, dst) = (address(src_low, src_high), address(dst_low, dst_high));
                    let width = u64::from(width) + 1;
                    let len = if first & MEM_COPY_PAGE_MODE == 0 {
                        assert_eq!([src_pitch, dst_pitch], [0, 0], "a byte copy of pitch 1");
                        width
                    } else {
                        let pages = (src % MEM_COPY_PAGE, dst % MEM_COPY_PAGE);
                        assert_eq!(pages, (0, 0), "a page copy of whole pages");
                        width * MEM_COPY_PAGE
                    };
                    // SAFETY: as above.
                    let bytes = unsafe { self.read(vm, src, len) };
                    // SAFETY: as above.
                    unsafe { self.write(vm, dst, &bytes) };
                    self.copies.push(len);
                    at += 40;
                }
            }
        }
    }

    fn target(&self, vm: u32, addr: u64, len: u64) -> Target {
        let bound = self.vm_ranges.iter().find(|bound| {
            bound.vm == vm && bound.addr <= addr && addr + len <= bound.addr + bound.range
        });
        let bound = bound.unwrap_or_else(|| panic!("{len} bytes at {addr:#x} of vm {vm}"));
        let into = addr - bound.addr;
        match bound.target {
            Target::Object { handle, offset } => Target::Object {
                handle,
                offset: offset + into,
            },
            Target::Host { address, read_only } => Target::Host {
                address: address + into,
                read_only,
            },
        }
    }

    /// # Safety
    ///
    /// Bytes in memory of the host must lie in memory that lives.
    unsafe fn read(&self, vm: u32, addr: u64, len: u64) -> Vec<u8> {
        let len = usize::try_from(len).unwrap();
        match self.target(vm, addr, len as u64) {
            Target::Object { handle, offset } => {
                let offset = usize::try_from(offset).unwrap();
                self.objects[&handle][offset..offset + len].to_vec()
            }
            // SAFETY: the caller vouches for the memory.
            Target::Host { address, .. } => unsafe {
                std::slice::from_raw_parts(address as *const u8, len).to_vec()
            },
        }
    }

    /// # Safety
    ///
    /// As for [`State::read`].
    unsafe fn write(&mut self, vm: u32, addr: u64, bytes: &[u8]) {
        match self.target(vm, addr, bytes.len() as u64) {
            Target::Object { handle, offset } => {
                let offset = usize::try_from(offset).unwrap();
                let object = self.objects.get_mut(&handle).expect("a bound object");
                object[offset..offset + bytes.len()].copy_from_slice(bytes);
            }
            // SAFETY: the caller vouches for the memory.
            Target::Host { address, .. } => unsafe {
                std::slice::from_raw_parts_mut(address as *mut u8, bytes.len())
                    .copy_from_slice(bytes);
            },
        }
    }

    fn resolve_syncobj(&self, handle: u32) -> Result<u32, Errno> {
        let root = self.syncobj_aliases.get(&handle).copied().unwrap_or(handle);
        self.syncobjs
            .contains_key(&root)
            .then_some(root)
            .ok_or(Errno::ENOENT)
    }

    fn signal_syncobj(&mut self, handle: u32, point: u64) {
        let Ok(root) = self.resolve_syncobj(handle) else {
            return;
        };
        let syncobj = self.syncobjs.get_mut(&root).expect("resolved syncobj");
        if point == 0 {
            syncobj.binary_signalled = true;
        } else {
            syncobj.signalled = syncobj.signalled.max(point);
        }
        let signalled = syncobj.signalled;
        let binary_signalled = syncobj.binary_signalled;
        syncobj.waiting.retain(|(wait_point, eventfd)| {
            let ready = if *wait_point == 0 {
                binary_signalled
            } else {
                *wait_point <= signalled
            };
            if ready {
                signal(eventfd);
            }
            !ready
        });
        let mut ready_transfers = Vec::new();
        self.transfers.retain(|&(src, src_point, dst, dst_point)| {
            let satisfied = src == root
                && if src_point == 0 {
                    binary_signalled
                } else {
                    src_point <= signalled
                };
            if satisfied {
                ready_transfers.push((dst, dst_point));
                false
            } else {
                true
            }
        });
        for (dst, dst_point) in ready_transfers {
            self.signal_syncobj(dst, dst_point);
        }
    }

    fn eventfd(&mut self, wait: &DrmSyncobjEventfd) -> Result<(), Errno> {
        if let Some(errno) = self.eventfd_fails {
            return Err(errno);
        }
        // SAFETY: the eventfd of the struct is open for as long as the ioctl runs.
        let eventfd = unsafe { BorrowedFd::borrow_raw(wait.fd) };
        let eventfd = rustix::io::fcntl_dupfd_cloexec(eventfd, 0).unwrap();
        let root = self.resolve_syncobj(wait.handle)?;
        let syncobj = self.syncobjs.get_mut(&root).ok_or(Errno::ENOENT)?;
        self.eventfds += 1;
        let ready = if wait.point == 0 {
            syncobj.binary_signalled
        } else {
            wait.point <= syncobj.signalled
        };
        if ready {
            signal(&eventfd);
        } else {
            syncobj.waiting.push((wait.point, eventfd));
        }
        Ok(())
    }

    fn syncobj_handle_to_fd(&mut self, export: &mut DrmSyncobjHandle) -> Result<(), Errno> {
        let root = self.resolve_syncobj(export.handle)?;
        let fd = memfd_create("ftlproxy-stand-in-syncobj", MemfdFlags::CLOEXEC)
            .expect("a memfd that stands in for a syncobj");
        assert!(
            self.syncobj_fds
                .insert(DmaBuf::of(fd.as_fd()), root)
                .is_none(),
            "fresh memfd inode cannot collide"
        );
        export.fd = fd.into_raw_fd();
        Ok(())
    }

    /// # Safety
    ///
    /// `import.fd` must be a valid open file descriptor for the duration of the call.
    unsafe fn syncobj_fd_to_handle(&mut self, import: &mut DrmSyncobjHandle) -> Result<(), Errno> {
        // SAFETY: the caller guarantees `import.fd` is open for the duration of the ioctl.
        let fd = unsafe { BorrowedFd::borrow_raw(import.fd) };
        let root = *self.syncobj_fds.get(&DmaBuf::of(fd)).ok_or(Errno::EINVAL)?;
        let alias = self.next();
        assert!(
            self.syncobj_aliases.insert(alias, root).is_none(),
            "fresh syncobj handle cannot collide"
        );
        import.handle = alias;
        Ok(())
    }

    fn syncobj_transfer(&mut self, transfer: &DrmSyncobjTransfer) -> Result<(), Errno> {
        let src = self.resolve_syncobj(transfer.src_handle)?;
        let dst = self.resolve_syncobj(transfer.dst_handle)?;
        let src_obj = self.syncobjs.get(&src).ok_or(Errno::ENOENT)?;
        let already_signalled = if transfer.src_point == 0 {
            src_obj.binary_signalled
        } else {
            transfer.src_point <= src_obj.signalled
        };
        if already_signalled {
            self.signal_syncobj(dst, transfer.dst_point);
        } else {
            self.transfers
                .push((src, transfer.src_point, dst, transfer.dst_point));
        }
        Ok(())
    }
}

fn signal(eventfd: &OwnedFd) {
    let increment = 1u64.to_ne_bytes();
    assert_eq!(
        rustix::io::write(eventfd, &increment).unwrap(),
        increment.len()
    );
}

/// # Safety
///
/// `ptr` must point to them, if `count` is not 0.
pub(crate) unsafe fn structs<T: FromBytes>(ptr: u64, count: u32) -> Vec<T> {
    if count == 0 {
        return Vec::new();
    }
    let len = count as usize * size_of::<T>();
    // SAFETY: the caller vouches for the pointer.
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
    let each = bytes.chunks_exact(size_of::<T>());
    each.map(|bytes| T::read_from_bytes(bytes).unwrap())
        .collect()
}

/// # Safety
///
/// The pointer to the operations of a bind with more than one must point to them.
unsafe fn operations(bind: &DrmXeVmBind) -> Vec<DrmXeVmBindOp> {
    if bind.num_binds == 1 {
        return vec![zerocopy::transmute!(bind.anon_1)];
    }
    let [vector, ..] = bind.anon_1.bindgen_union_field;
    // SAFETY: the caller vouches for the pointer.
    unsafe { structs(vector, bind.num_binds) }
}

fn syncobj(sync: &DrmXeSync) -> (u32, bool) {
    let [handle, _]: [u32; 2] = zerocopy::transmute!(sync.anon_1.bindgen_union_field);
    (handle, sync.flags & DRM_XE_SYNC_FLAG_SIGNAL != 0)
}

/// # Safety
///
/// `addr` must be the address of a `u64` that others reach as atomics only.
unsafe fn fence(addr: u64) -> &'static AtomicU64 {
    // SAFETY: the caller vouches for the address.
    unsafe { AtomicU64::from_ptr(addr as *mut u64) }
}

impl FakeNode {
    /// # Safety
    ///
    /// The struct must be that of the command, and point to its handles and points.
    unsafe fn copier_ioctl(
        &self,
        cmd: u32,
        arg: *mut c_void,
        args: &mut [u8],
    ) -> Result<(), Errno> {
        match cmd {
            DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY => {
                self.update(args, |state, get: &mut DrmXeExecQueueGetProperty| {
                    assert_eq!(get.property, DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN);
                    if !state.queues.contains(&get.exec_queue_id) {
                        return Err(Errno::ENOENT);
                    }
                    get.value = u64::from(state.reset.contains(&get.exec_queue_id));
                    Ok(())
                })
            }
            DRM_IOCTL_XE_VM_DESTROY => self.update(args, |state, destroy: &mut DrmXeVmDestroy| {
                state.vm_ranges.retain(|bound| bound.vm != destroy.vm_id);
                state.destroyed_vms.push(destroy.vm_id);
                Ok(())
            }),
            DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT => {
                // SAFETY: the caller vouches that the argument is the struct of the command.
                let wait = unsafe { &*arg.cast::<DrmSyncobjTimelineWait>() };
                // SAFETY: the caller vouches that the struct points to `count_handles` handles.
                let handles = unsafe { structs::<u32>(wait.handles, wait.count_handles) };
                // SAFETY: the caller vouches that the struct points to `count_handles` points.
                let points = unsafe { structs::<u64>(wait.points, wait.count_handles) };
                let mut state = self.state();
                for (&handle, point) in handles.iter().zip(points) {
                    state.timeline_waits.push((handle, point));
                    self.shared.changed.notify_all();
                    loop {
                        if let Some(errno) = state.timeline_wait_fails {
                            return Err(errno);
                        }
                        let root = state.resolve_syncobj(handle)?;
                        let signalled = state.syncobjs.get(&root).ok_or(Errno::ENOENT)?.signalled;
                        if signalled >= point {
                            break;
                        }
                        state = self.shared.changed.wait(state).unwrap();
                    }
                }
                Ok(())
            }
            _ => unreachable!("the copier issues no ioctl {cmd:#x}"),
        }
    }

    /// # Safety
    ///
    /// `arg` must point to the argument struct of `cmd`, and any pointer or fd fields must remain
    /// valid for the duration of the ioctl.
    unsafe fn syncobj_ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        match cmd {
            DRM_IOCTL_SYNCOBJ_DESTROY => {
                // SAFETY: the argument is the struct of the command.
                let destroy = unsafe { &*arg.cast::<DrmSyncobjDestroy>() };
                let mut state = self.state();
                if state.syncobj_aliases.remove(&destroy.handle).is_some() {
                    return Ok(());
                }
                let referenced_by_export = state
                    .syncobj_fds
                    .values()
                    .any(|&root| root == destroy.handle)
                    || state
                        .syncobj_aliases
                        .values()
                        .any(|&root| root == destroy.handle);
                if referenced_by_export {
                    return Ok(());
                }
                state
                    .syncobjs
                    .remove(&destroy.handle)
                    .is_some()
                    .then_some(())
                    .ok_or(Errno::ENOENT)
            }
            DRM_IOCTL_SYNCOBJ_CREATE => {
                // SAFETY: the argument is the struct of the command.
                let create = unsafe { &mut *arg.cast::<DrmSyncobjCreate>() };
                let mut state = self.state();
                create.handle = state.next();
                let replaced = state.syncobjs.insert(create.handle, Syncobj::default());
                assert!(replaced.is_none(), "syncobj {} is new", create.handle);
                Ok(())
            }
            DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD => {
                // SAFETY: the argument is the struct of the command.
                self.state()
                    .syncobj_handle_to_fd(unsafe { &mut *arg.cast() })
            }
            DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE => {
                // SAFETY: the argument is the struct of the command.
                let import = unsafe { &mut *arg.cast() };
                // SAFETY: `import.fd` is open for the duration of the ioctl.
                unsafe { self.state().syncobj_fd_to_handle(import) }
            }
            DRM_IOCTL_SYNCOBJ_TRANSFER => {
                // SAFETY: the argument is the struct of the command.
                self.state().syncobj_transfer(unsafe { &*arg.cast() })
            }
            DRM_IOCTL_SYNCOBJ_SIGNAL => {
                // SAFETY: the argument is the struct of the command.
                let array = unsafe { &*arg.cast::<DrmSyncobjArray>() };
                assert_eq!(array.count_handles, 1);
                // SAFETY: the struct points to one handle.
                let handle = unsafe { *(array.handles as *const u32) };
                let mut state = self.state();
                let root = state.resolve_syncobj(handle)?;
                state.signal_syncobj(root, 0);
                self.shared.changed.notify_all();
                Ok(())
            }
            DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL => {
                // SAFETY: the argument is the struct of the command.
                let array = unsafe { &*arg.cast::<DrmSyncobjTimelineArray>() };
                assert_eq!(array.count_handles, 1);
                // SAFETY: the struct points to one handle.
                let handle = unsafe { *(array.handles as *const u32) };
                // SAFETY: the struct points to one point.
                let point = unsafe { *(array.points as *const u64) };
                let mut state = self.state();
                let root = state.resolve_syncobj(handle)?;
                state.signal_syncobj(root, point);
                self.shared.changed.notify_all();
                Ok(())
            }
            DRM_IOCTL_SYNCOBJ_EVENTFD => {
                // SAFETY: the argument is the struct of the command.
                self.state().eventfd(unsafe { &*arg.cast() })
            }
            DRM_IOCTL_SYNCOBJ_QUERY => {
                // SAFETY: the argument is the struct of the command.
                let query = unsafe { &*arg.cast::<DrmSyncobjTimelineArray>() };
                assert_eq!(query.count_handles, 1);
                // SAFETY: the struct of the command points to its one handle.
                let handle = unsafe { *(query.handles as *const u32) };
                // SAFETY: the struct of the command points to its one point, which the caller
                // reads back once the call returns.
                let point = unsafe { &mut *(query.points as *mut u64) };
                let state = self.state();
                if let Some(errno) = state.query_fails {
                    return Err(errno);
                }
                let root = state.resolve_syncobj(handle)?;
                *point = state.syncobjs.get(&root).ok_or(Errno::ENOENT)?.signalled;
                Ok(())
            }
            _ => unreachable!("only syncobj ioctls are routed here"),
        }
    }
}

impl DeviceFile for FakeNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: the caller passes the argument struct of the command, which has the size that
        // the command encodes.
        let args =
            unsafe { std::slice::from_raw_parts_mut(arg.cast(), ftlproxy_uapi::ioc_size(cmd)) };
        match cmd {
            DRM_IOCTL_XE_VM_CREATE => self.update(args, |state, create: &mut DrmXeVmCreate| {
                create.vm_id = state.next();
                Ok(())
            }),
            DRM_IOCTL_XE_EXEC_QUEUE_CREATE => self.update(args, |state, create| {
                // SAFETY: the rebuild and the copier point the struct at its engines.
                unsafe { state.create_queue(create) };
                Ok(())
            }),
            DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY
            | DRM_IOCTL_XE_VM_DESTROY
            | DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT => {
                // SAFETY: the caller vouches for the argument.
                unsafe { self.copier_ioctl(cmd, arg, args) }
            }
            DRM_IOCTL_XE_EXEC_QUEUE_DESTROY => {
                self.update(args, |state, destroy: &mut DrmXeExecQueueDestroy| {
                    state.queues.retain(|queue| *queue != destroy.exec_queue_id);
                    state.reset.push(destroy.exec_queue_id);
                    Ok(())
                })?;
                self.shared.changed.notify_all();
                Ok(())
            }
            DRM_IOCTL_SYNCOBJ_DESTROY
            | DRM_IOCTL_SYNCOBJ_CREATE
            | DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD
            | DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE
            | DRM_IOCTL_SYNCOBJ_TRANSFER
            | DRM_IOCTL_SYNCOBJ_SIGNAL
            | DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL
            | DRM_IOCTL_SYNCOBJ_EVENTFD
            | DRM_IOCTL_SYNCOBJ_QUERY => {
                // SAFETY: the caller vouches for the syncobj ioctl argument.
                unsafe { self.syncobj_ioctl(cmd, arg) }
            }
            // SAFETY: the waits of the host are on objects and on user fences that it accesses as
            // atomics, and the session accesses their timeouts as atomics only.
            DRM_IOCTL_XE_WAIT_USER_FENCE => unsafe { self.wait(arg.cast()) },
            DRM_IOCTL_XE_DEVICE_QUERY => (self.query)(cmd, args),
            DRM_IOCTL_XE_GEM_CREATE => self.update(args, |state, create: &mut DrmXeGemCreate| {
                create.handle = state.next();
                let replaced = state.objects.insert(
                    create.handle,
                    vec![0; usize::try_from(create.size).unwrap()],
                );
                assert!(replaced.is_none(), "object {} is new", create.handle);
                if create.vm_id != 0 {
                    let replaced = state.object_vms.insert(create.handle, create.vm_id);
                    assert!(replaced.is_none(), "object {} is new", create.handle);
                }
                Ok(())
            }),
            DRM_IOCTL_XE_GEM_MMAP_OFFSET => {
                self.update(args, |state, offset: &mut DrmXeGemMmapOffset| {
                    state.check_open(offset.handle)?;
                    offset.offset = mmap_offset(offset.handle);
                    Ok(())
                })
            }
            DRM_IOCTL_GEM_CLOSE => self.update(args, |state, close: &mut GemCloseArgs| {
                state.check_open(close.handle)?;
                state.closed.push(close.handle);
                Ok(())
            }),
            // SAFETY: the rebuild points the struct at the operations and the entries.
            DRM_IOCTL_XE_VM_BIND => self.update(args, |state, bind| unsafe { state.bind(bind) }),
            DRM_IOCTL_XE_EXEC => self.update(args, |state, exec| match state.exec_fails {
                Some(errno) => Err(errno),
                // SAFETY: the rebuild points the struct at the entries, and the copier at a batch
                // in its staging buffer, which lives while its VM maps it.
                None => unsafe { state.exec(exec) },
            }),
            _ => panic!("the stand-in has no ioctl {cmd:#x}"),
        }
    }
}

impl Node for FakeNode {
    fn map(&self, handle: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
        self.state().check_open(handle)?;
        Ok(Arc::new(FakeMapping {
            shared: self.shared.clone(),
            handle,
        }))
    }

    fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
        let _state = self.state();
        self.shared.changed.notify_all();
        Ok(())
    }

    fn handle_to_fd(&self, handle: u32) -> Result<OwnedFd, Errno> {
        let mut state = self.state();
        state.check_open(handle)?;
        let buffer = memfd_create("ftlproxy-stand-in-dma-buf", MemfdFlags::CLOEXEC)
            .expect("a memfd that stands in for a dma-buf");
        let _new_inode = state.dma_bufs.insert(DmaBuf::of(buffer.as_fd()), handle);
        state.exported.push(handle);
        Ok(buffer)
    }

    /// The handle of the object of the dma-buf, which the dma-buf holds after its last handle
    /// closed: an import then gets a handle of its own for it.
    fn fd_to_handle(&self, buffer: BorrowedFd<'_>) -> Result<u32, Errno> {
        let mut state = self.state();
        let dma_buf = DmaBuf::of(buffer);
        let handle = *state.dma_bufs.get(&dma_buf).ok_or(Errno::EINVAL)?;
        if state.check_open(handle).is_ok() {
            return Ok(handle);
        }
        let bytes = state
            .objects
            .remove(&handle)
            .expect("the object of a dma-buf");
        let reopened = state.next();
        let _new_handle = state.objects.insert(reopened, bytes);
        let _reopened = state.dma_bufs.insert(dma_buf, reopened);
        Ok(reopened)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

pub(crate) fn node_file(node: &Arc<FakeNode>) -> NodeFile {
    NodeFile {
        node: node.clone(),
        file: node.file().clone(),
    }
}

struct FakeMapping {
    shared: Arc<Shared>,
    handle: u32,
}

impl FakeMapping {
    fn bytes<T>(&self, apply: impl FnOnce(&mut Vec<u8>) -> T) -> T {
        let mut state = lock(&self.shared.state);
        apply(
            state
                .objects
                .get_mut(&self.handle)
                .expect("a mapped object"),
        )
    }
}

impl Mapped for FakeMapping {
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), Errno> {
        self.bytes(|bytes| out.copy_from_slice(&bytes[offset..offset + out.len()]));
        Ok(())
    }

    fn write(&self, offset: usize, written: &[u8]) -> Result<(), Errno> {
        self.bytes(|bytes| bytes[offset..offset + written.len()].copy_from_slice(written));
        self.shared.changed.notify_all();
        Ok(())
    }

    fn address(&self, offset: usize) -> u64 {
        self.bytes(|bytes| bytes.as_ptr().addr() + offset) as u64
    }
}
