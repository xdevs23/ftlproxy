// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::sync::{Arc, Mutex};

use ftlproxy_exec_local::NodeFile;
use ftlproxy_file_vm_stand_in::uapi::{
    AsyncVa, BatchInfo, GemCreate, IOCTL_ASYNC_VA, IOCTL_GEM_CREATE, IOCTL_MESSAGE,
    IOCTL_POINTER_TREE, IOCTL_QUEUE_CREATE, IOCTL_QUEUE_DESTROY, IOCTL_QUEUE_WITH_OBJECT_CREATE,
    IOCTL_RECORD_SUBMIT, IOCTL_SPLIT_SUBMIT, IOCTL_SUBMIT, IOCTL_UNION_OP, IOCTL_VA, Message,
    PointerGroup, PointerItem, PointerTree, QUEUE_OBJECT_SIZE, QueueCreate, QueueDestroy,
    QueueWithObjectCreate, RECORD_KIND_BATCH, RECORD_KIND_SIGNAL, RECORD_KIND_WAIT, RecordSubmit,
    RecordSubmitIn, RecordSubmitOut, SYNC_SIGNAL, SYNC_USER_FENCE, SplitSubmit, Submit,
    SubmitRecord, SyncEntry, SyncPoint, UnionOp, UnionOpIn, UnionOpOut, Va, VaOp,
};
use ftlproxy_host_driver::{DeviceFile, Mapped, Node};
use ftlproxy_mutex_lock::lock;
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::Errno;
use zerocopy::{FromBytes, IntoBytes};

use crate::fake::{FakeNode, State, structs};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SeenUnionOp {
    pub(super) handle: u32,
    pub(super) tail_handle: u32,
    pub(super) data: Vec<u8>,
    pub(super) tail: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SeenGroup {
    pub(super) handle: u32,
    pub(super) items: Vec<(u32, Vec<u8>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SeenPointerTree {
    pub(super) groups: Vec<SeenGroup>,
    pub(super) tail: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SeenRecordSubmit {
    pub(super) queue: u32,
    pub(super) batches: Vec<BatchInfo>,
    pub(super) waited: Vec<(u32, u64)>,
    pub(super) signalled: Vec<(u32, u64)>,
}

/// A file of the stand-in driver on the host: the objects, syncobjs and queues of [`FakeNode`],
/// whose files own one VM, which runs every operation of a VA call.
pub(super) struct StandInNode {
    fake: FakeNode,
    commands: Mutex<Vec<u32>>,
    ops: Mutex<Vec<VaOp>>,
    fail_next: Mutex<Option<Errno>>,
    union_out: Mutex<UnionOpOut>,
    union_ops: Mutex<Vec<SeenUnionOp>>,
    pointer_trees: Mutex<Vec<SeenPointerTree>>,
    record_submits: Mutex<Vec<SeenRecordSubmit>>,
    record_submit_seq: Mutex<u64>,
}

impl StandInNode {
    pub(super) fn new() -> StandInNode {
        StandInNode {
            fake: FakeNode::without_queries(),
            commands: Mutex::default(),
            ops: Mutex::default(),
            fail_next: Mutex::default(),
            union_out: Mutex::default(),
            union_ops: Mutex::default(),
            pointer_trees: Mutex::default(),
            record_submits: Mutex::default(),
            record_submit_seq: Mutex::default(),
        }
    }

    pub(super) fn fake(&self) -> &FakeNode {
        &self.fake
    }

    /// The commands of the stand-in driver that ran, in order.
    pub(super) fn commands(&self) -> Vec<u32> {
        lock(&self.commands).clone()
    }

    /// The operations of every VA call that ran, in order.
    pub(super) fn ops(&self) -> Vec<VaOp> {
        lock(&self.ops).clone()
    }

    pub(super) fn set_fail_next(&self, errno: Errno) {
        *lock(&self.fail_next) = Some(errno);
    }

    pub(super) fn set_union_out(&self, out: UnionOpOut) {
        *lock(&self.union_out) = out;
    }

    pub(super) fn union_ops(&self) -> Vec<SeenUnionOp> {
        lock(&self.union_ops).clone()
    }

    pub(super) fn pointer_trees(&self) -> Vec<SeenPointerTree> {
        lock(&self.pointer_trees).clone()
    }

    pub(super) fn set_record_submit_seq(&self, seq: u64) {
        *lock(&self.record_submit_seq) = seq;
    }

    pub(super) fn record_submits(&self) -> Vec<SeenRecordSubmit> {
        lock(&self.record_submits).clone()
    }

    /// # Safety
    ///
    /// The struct must point to its `data_len` and `tail_len` byte buffers.
    unsafe fn union_op(&self, args: &mut [u8]) -> Result<(), Errno> {
        self.fake.update(args, |state, arg: &mut UnionOp| {
            let input = UnionOpIn::read_from_bytes(arg.as_bytes()).unwrap();
            if !state.objects.contains_key(&input.handle)
                || !state.objects.contains_key(&input.tail_handle)
            {
                return Err(Errno::ENOENT);
            }
            // SAFETY: rebuild pointed `data_ptr` and `tail_ptr` at host buffers of those lengths.
            let data = unsafe { structs::<u8>(input.data_ptr, input.data_len) };
            // SAFETY: rebuild pointed `tail_ptr` at a host buffer of `tail_len` bytes.
            let tail = unsafe { structs::<u8>(input.tail_ptr, input.tail_len) };
            lock(&self.union_ops).push(SeenUnionOp {
                handle: input.handle,
                tail_handle: input.tail_handle,
                data,
                tail,
            });
            if let Some(errno) = lock(&self.fail_next).take() {
                return Err(errno);
            }
            let out = *lock(&self.union_out);
            arg.as_mut_bytes()[..size_of::<UnionOpOut>()].copy_from_slice(out.as_bytes());
            Ok(())
        })
    }

    /// # Safety
    ///
    /// The struct must point to its rebuilt pointer tree and trailing blob.
    unsafe fn pointer_tree(&self, args: &mut [u8]) -> Result<(), Errno> {
        self.fake.update(args, |state, tree: &mut PointerTree| {
            // SAFETY: rebuild allocated a table of `num_groups` host pointers.
            let group_ptrs = unsafe { structs::<u64>(tree.groups, tree.num_groups) };
            let mut groups = Vec::new();
            for group_ptr in group_ptrs {
                // SAFETY: each entry points to one rebuilt `PointerGroup`.
                let [group]: [PointerGroup; 1] = unsafe { structs::<PointerGroup>(group_ptr, 1) }
                    .try_into()
                    .unwrap();
                if !state.objects.contains_key(&group.handle) {
                    return Err(Errno::ENOENT);
                }
                // SAFETY: rebuild allocated `num_items` contiguous `PointerItem`s.
                let items = unsafe { structs::<PointerItem>(group.items, group.num_items) };
                let mut seen_items = Vec::new();
                for item in items {
                    // SAFETY: rebuild allocated `data_len` bytes for each item blob.
                    let data = unsafe { structs::<u8>(item.data, item.data_len) };
                    seen_items.push((item.tag, data));
                }
                groups.push(SeenGroup {
                    handle: group.handle,
                    items: seen_items,
                });
            }
            // SAFETY: rebuild allocated `tail_len` bytes for the trailing blob.
            let tail = unsafe { structs::<u8>(tree.tail_blob, tree.tail_len) };
            lock(&self.pointer_trees).push(SeenPointerTree { groups, tail });
            if let Some(errno) = lock(&self.fail_next).take() {
                return Err(errno);
            }
            Ok(())
        })
    }

    /// # Safety
    ///
    /// The struct must point to its rebuilt pointer array of `SubmitRecord`s and their payloads.
    unsafe fn record_submit(&self, args: &mut [u8]) -> Result<(), Errno> {
        self.fake.update(args, |state, arg: &mut RecordSubmit| {
            let input = RecordSubmitIn::read_from_bytes(arg.as_bytes()).unwrap();
            if !state.queues.contains(&input.queue) {
                return Err(Errno::ENOENT);
            }
            // SAFETY: rebuild allocated a table of `num_records` host pointers.
            let rec_ptrs = unsafe { structs::<u64>(input.records, input.num_records) };
            let mut batches = Vec::new();
            let mut waited = Vec::new();
            let mut signalled = Vec::new();
            for rec_ptr in rec_ptrs {
                // SAFETY: each table entry points to one rebuilt `SubmitRecord`.
                let [record]: [SubmitRecord; 1] = unsafe { structs::<SubmitRecord>(rec_ptr, 1) }
                    .try_into()
                    .unwrap();
                match record.kind {
                    RECORD_KIND_BATCH => {
                        // SAFETY: rebuild allocated `record.count` `BatchInfo` entries.
                        let entries = unsafe { structs::<BatchInfo>(record.payload, record.count) };
                        for entry in &entries {
                            if !state.objects.contains_key(&entry.handle) {
                                return Err(Errno::ENOENT);
                            }
                        }
                        batches.extend(entries);
                    }
                    RECORD_KIND_WAIT => {
                        // SAFETY: rebuild allocated `record.count` `SyncPoint` wait entries.
                        let entries = unsafe { structs::<SyncPoint>(record.payload, record.count) };
                        for entry in entries {
                            if !state.syncobjs.contains_key(&entry.handle) {
                                return Err(Errno::ENOENT);
                            }
                            state.waited.push((entry.handle, entry.point));
                            waited.push((entry.handle, entry.point));
                        }
                    }
                    RECORD_KIND_SIGNAL => {
                        // SAFETY: rebuild allocated `record.count` `SyncPoint` signal entries.
                        let entries = unsafe { structs::<SyncPoint>(record.payload, record.count) };
                        for entry in entries {
                            if !state.syncobjs.contains_key(&entry.handle) {
                                return Err(Errno::ENOENT);
                            }
                            state.submitted.push((entry.handle, entry.point));
                            signalled.push((entry.handle, entry.point));
                        }
                    }
                    _ => return Err(Errno::EINVAL),
                }
            }
            lock(&self.record_submits).push(SeenRecordSubmit {
                queue: input.queue,
                batches,
                waited,
                signalled,
            });
            if let Some(errno) = lock(&self.fail_next).take() {
                return Err(errno);
            }
            let out = RecordSubmitOut {
                seq: *lock(&self.record_submit_seq),
            };
            arg.as_mut_bytes()[..size_of::<RecordSubmitOut>()].copy_from_slice(out.as_bytes());
            Ok(())
        })
    }

    /// # Safety
    ///
    /// The struct must point to its `num_syncs` entries.
    unsafe fn submit(&self, args: &mut [u8]) -> Result<(), Errno> {
        self.fake.update(args, |state, submit: &mut Submit| {
            if !state.queues.contains(&submit.queue) {
                return Err(Errno::ENOENT);
            }
            // SAFETY: the caller vouches for the pointer.
            let syncs = unsafe { structs::<SyncEntry>(submit.syncs, submit.num_syncs) };
            for sync in syncs
                .iter()
                .filter(|sync| sync.flags & SYNC_USER_FENCE == 0)
            {
                if !state.syncobjs.contains_key(&sync.handle) {
                    return Err(Errno::ENOENT);
                }
                let points = if sync.flags & SYNC_SIGNAL == 0 {
                    &mut state.waited
                } else {
                    &mut state.submitted
                };
                points.push((sync.handle, sync.point));
            }
            Ok(())
        })
    }

    /// # Safety
    ///
    /// The struct must point to its `num_ops` operations.
    unsafe fn va(&self, args: &mut [u8]) -> Result<(), Errno> {
        self.fake.update(args, |_, va: &mut Va| {
            // SAFETY: the caller vouches for the pointer.
            let ops = unsafe { structs::<VaOp>(va.ops, va.num_ops) };
            lock(&self.ops).extend(ops);
            Ok(())
        })
    }

    /// # Safety
    ///
    /// The struct must point to `num_waits` waits and `num_signals` signals.
    unsafe fn split_submit(&self, args: &mut [u8]) -> Result<(), Errno> {
        self.fake.update(args, |state, submit: &mut SplitSubmit| {
            if !state.queues.contains(&submit.queue) {
                return Err(Errno::ENOENT);
            }
            // SAFETY: the caller guarantees that the struct points to `num_waits` waits.
            let waits = unsafe { structs::<SyncPoint>(submit.waits, submit.num_waits) };
            // SAFETY: the caller guarantees that the struct points to `num_signals` signals.
            let signals = unsafe { structs::<SyncPoint>(submit.signals, submit.num_signals) };
            record_waits_and_signals(state, &waits, &signals)
        })
    }

    /// # Safety
    ///
    /// The struct must point to `num_ops` operations, `num_waits` waits and `num_signals` signals.
    unsafe fn async_va(&self, args: &mut [u8]) -> Result<(), Errno> {
        self.fake.update(args, |state, va: &mut AsyncVa| {
            if let Some(errno) = lock(&self.fail_next).take() {
                return Err(errno);
            }
            // SAFETY: the caller guarantees that the struct points to `num_waits` waits.
            let waits = unsafe { structs::<SyncPoint>(va.waits, va.num_waits) };
            // SAFETY: the caller guarantees that the struct points to `num_signals` signals.
            let signals = unsafe { structs::<SyncPoint>(va.signals, va.num_signals) };
            record_waits_and_signals(state, &waits, &signals)?;
            // SAFETY: the caller guarantees that the struct points to `num_ops` operations.
            let ops = unsafe { structs::<VaOp>(va.ops, va.num_ops) };
            lock(&self.ops).extend(ops);
            Ok(())
        })
    }

    fn message(args: &mut [u8]) -> Result<(), Errno> {
        let payload = args.get_mut(size_of::<Message>()..).ok_or(Errno::EINVAL)?;
        payload.reverse();
        Ok(())
    }
}

impl DeviceFile for StandInNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: the caller passes as many argument bytes as the command encodes.
        let args =
            unsafe { std::slice::from_raw_parts_mut(arg.cast(), ftlproxy_uapi::ioc_size(cmd)) };
        let fake = &self.fake;
        let ran = match cmd {
            IOCTL_GEM_CREATE => fake.update(args, |state, create: &mut GemCreate| {
                create.handle = state.next();
                let bytes = vec![0; usize::try_from(create.size).unwrap()];
                let replaced = state.objects.insert(create.handle, bytes);
                assert!(replaced.is_none(), "object {} is new", create.handle);
                Ok(())
            }),
            IOCTL_QUEUE_CREATE => fake.update(args, |state, create: &mut QueueCreate| {
                create.queue = state.next();
                state.queues.push(create.queue);
                Ok(())
            }),
            IOCTL_QUEUE_DESTROY => fake.update(args, |state, destroy: &mut QueueDestroy| {
                state.queues.retain(|queue| *queue != destroy.queue);
                Ok(())
            }),
            IOCTL_QUEUE_WITH_OBJECT_CREATE => {
                fake.update(args, |state, create: &mut QueueWithObjectCreate| {
                    create.queue = state.next();
                    state.queues.push(create.queue);
                    create.object = state.next();
                    let bytes = vec![0; usize::try_from(QUEUE_OBJECT_SIZE).unwrap()];
                    let replaced = state.objects.insert(create.object, bytes);
                    assert!(replaced.is_none(), "object {} is new", create.object);
                    Ok(())
                })
            }
            // SAFETY: the rebuild points the struct at its operations.
            IOCTL_VA => unsafe { self.va(args) },
            // SAFETY: the rebuild points the struct at its entries.
            IOCTL_SUBMIT => unsafe { self.submit(args) },
            // SAFETY: the rebuild points the struct at its input buffers.
            IOCTL_UNION_OP => unsafe { self.union_op(args) },
            // SAFETY: the rebuild points the struct at its nested pointer tree and blob.
            IOCTL_POINTER_TREE => unsafe { self.pointer_tree(args) },
            // SAFETY: the rebuild points the struct at its record pointer table and payloads.
            IOCTL_RECORD_SUBMIT => unsafe { self.record_submit(args) },
            // SAFETY: the executor points the struct at the waits and the signals.
            IOCTL_SPLIT_SUBMIT => unsafe { self.split_submit(args) },
            // SAFETY: the executor points the struct at the operations, the waits and the signals.
            IOCTL_ASYNC_VA => unsafe { self.async_va(args) },
            _ if ioc_nr(cmd) == ioc_nr(IOCTL_MESSAGE) => StandInNode::message(args),
            // SAFETY: the caller vouches for the argument.
            _ => return unsafe { fake.ioctl(cmd, arg) },
        };
        lock(&self.commands).push(cmd);
        ran
    }
}

impl Node for StandInNode {
    fn map(&self, handle: u32, size: u64) -> Result<Arc<dyn Mapped>, Errno> {
        self.fake.map(handle, size)
    }

    fn interrupt(&self, thread: RawPthread) -> Result<(), Errno> {
        self.fake.interrupt(thread)
    }

    fn handle_to_fd(&self, handle: u32) -> Result<OwnedFd, Errno> {
        self.fake.handle_to_fd(handle)
    }

    fn fd_to_handle(&self, buffer: BorrowedFd<'_>) -> Result<u32, Errno> {
        self.fake.fd_to_handle(buffer)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        self.fake.reopen()
    }
}

pub(super) fn node_file(node: &Arc<StandInNode>) -> NodeFile {
    NodeFile {
        node: node.clone(),
        file: node.fake.file().clone(),
    }
}

fn record_waits_and_signals(
    state: &mut State,
    waits: &[SyncPoint],
    signals: &[SyncPoint],
) -> Result<(), Errno> {
    if waits
        .iter()
        .chain(signals)
        .any(|sync| !state.syncobjs.contains_key(&sync.handle))
    {
        return Err(Errno::ENOENT);
    }
    let point = |sync: &SyncPoint| (sync.handle, sync.point);
    state.waited.extend(waits.iter().map(point));
    state.submitted.extend(signals.iter().map(point));
    Ok(())
}
