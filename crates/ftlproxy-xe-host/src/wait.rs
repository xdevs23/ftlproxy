// SPDX-License-Identifier: GPL-3.0-only

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicI64, Ordering};

use ftlproxy_core::driver::Condition;
use ftlproxy_host_driver::{Node, UserFenceWait, WaitEnd};
use ftlproxy_uapi_xe::{DRM_IOCTL_XE_WAIT_USER_FENCE, DrmXeWaitUserFence};
use ftlproxy_wire::Errno;
use ftlproxy_xe::wait::{WAIT_USER_FENCE_FOREVER, encode_compare};

const NO_QUEUE: u32 = 0;

// xe ends a wait that specifies a queue with `EIO` once the queue is reset, banned or
// killed, and kills a queue that it destroys (`xe_wait_user_fence_ioctl` in
// xe_wait_user_fence.c and `xe_exec_queue_kill` in xe_exec_queue.c of Linux 7.2.9, checked
// on 2026-11-28):
// <https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/tree/drivers/gpu/drm/xe/xe_wait_user_fence.c?h=v7.2.9>
// <https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/tree/drivers/gpu/drm/xe/xe_exec_queue.c?h=v7.2.9>
const QUEUE_ENDED: Errno = Errno::EIO;
const QUEUE_LOOKUP_FAILED: Errno = Errno::ENOENT;

pub(crate) struct Waiting {
    args: UnsafeCell<DrmXeWaitUserFence>,
    on_queue: bool,
}

// SAFETY: the threads reach the struct through its raw pointer only, the timeout as an atomic,
// and the kernel writes it while the ioctl runs.
unsafe impl Sync for Waiting {}

impl Waiting {
    pub(crate) fn new(addr: u64, condition: Condition, queue: Option<u32>) -> Waiting {
        let args = DrmXeWaitUserFence {
            addr,
            op: encode_compare(condition.compare),
            value: condition.value,
            mask: condition.mask,
            exec_queue_id: queue.unwrap_or(NO_QUEUE),
            ..Default::default()
        };
        Waiting {
            args: UnsafeCell::new(args),
            on_queue: queue.is_some(),
        }
    }

    fn timeout(&self) -> &AtomicI64 {
        let args = self.args.get();
        // SAFETY: `args` points to the struct in the cell of `self`, and taking the address of a
        // field reads nothing.
        let timeout = unsafe { &raw mut (*args).timeout };
        // SAFETY: the timeout is an aligned `i64` of the struct, which every thread accesses as an
        // atomic.
        unsafe { AtomicI64::from_ptr(timeout) }
    }
}

impl UserFenceWait for Waiting {
    fn arm(&self) {
        self.timeout()
            .store(WAIT_USER_FENCE_FOREVER, Ordering::SeqCst);
    }

    fn disarm(&self) {
        self.timeout().store(0, Ordering::SeqCst);
    }

    unsafe fn wait(&self, node: &dyn Node) -> WaitEnd {
        // SAFETY: the ioctl is the only way to wait on a user fence of xe. The struct is the one
        // of the command, with no extension, and it points to the `u64` that the caller vouches
        // for.
        match unsafe { node.ioctl(DRM_IOCTL_XE_WAIT_USER_FENCE, self.args.get().cast()) } {
            Ok(()) => WaitEnd::Met,
            Err(errno) if errno == Errno::EINTR => WaitEnd::Woken,
            Err(errno) if errno == Errno::ETIME => WaitEnd::Disarmed,
            Err(errno) if errno == QUEUE_ENDED && self.on_queue => WaitEnd::QueueEnded(errno),
            Err(errno) if errno == QUEUE_LOOKUP_FAILED && self.on_queue => {
                WaitEnd::QueueEnded(QUEUE_ENDED)
            }
            Err(errno) => WaitEnd::Failed(errno),
        }
    }
}
