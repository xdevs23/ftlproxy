// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::sync::{Arc, Mutex};

use ftlproxy_exec_local::NodeFile;
use ftlproxy_file_vm_stand_in::uapi::{
    GemCreate, IOCTL_GEM_CREATE, IOCTL_QUEUE_CREATE, IOCTL_QUEUE_DESTROY, IOCTL_SUBMIT, IOCTL_VA,
    QueueCreate, QueueDestroy, SYNC_SIGNAL, SYNC_USER_FENCE, Submit, SyncEntry, Va, VaOp,
};
use ftlproxy_host_driver::{DeviceFile, Mapped, Node};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::Errno;

use crate::fake::{FakeNode, structs};

/// A file of the stand-in driver on the host: the objects, syncobjs and queues of [`FakeNode`],
/// whose files own one VM, which runs every operation of a VA call.
pub(super) struct StandInNode {
    fake: FakeNode,
    commands: Mutex<Vec<u32>>,
    ops: Mutex<Vec<VaOp>>,
}

impl StandInNode {
    pub(super) fn new() -> StandInNode {
        StandInNode {
            fake: FakeNode::without_queries(),
            commands: Mutex::default(),
            ops: Mutex::default(),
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
}

impl DeviceFile for StandInNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: the caller passes the argument struct of the command, which has the size that
        // the command encodes.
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
            // SAFETY: the rebuild points the struct at its operations.
            IOCTL_VA => unsafe { self.va(args) },
            // SAFETY: the rebuild points the struct at its entries.
            IOCTL_SUBMIT => unsafe { self.submit(args) },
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
}

pub(super) fn node_file(node: &Arc<StandInNode>) -> NodeFile {
    NodeFile {
        node: node.clone(),
        file: node.fake.file().clone(),
    }
}
