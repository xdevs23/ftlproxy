// SPDX-License-Identifier: GPL-2.0-only

use core::ffi::CStr;
use core::ops::Deref;
use core::ptr::NonNull;

use kernel::prelude::*;
use kernel::workqueue::Queue;

use crate::function::DRIVER_NAME;
use crate::sys;

pub(crate) struct OwnedQueue(NonNull<sys::workqueue_struct>);

// SAFETY: the kernel allows queuing to, flushing and destroying a workqueue from any thread.
unsafe impl Send for OwnedQueue {}

// SAFETY: as for `Send`.
unsafe impl Sync for OwnedQueue {}

impl OwnedQueue {
    pub(crate) fn new(purpose: &CStr) -> Result<Self> {
        // SAFETY: both names are strings, which the allocation copies into the queue.
        let queue = unsafe {
            sys::ftlproxy_alloc_workqueue(DRIVER_NAME.as_ptr().cast(), purpose.as_ptr().cast())
        };
        NonNull::new(queue).map(Self).ok_or(ENOMEM)
    }

    pub(crate) fn flush(&self) {
        // SAFETY: the queue is valid until `drop` destroys it.
        unsafe { sys::__flush_workqueue(self.0.as_ptr()) };
    }
}

impl Deref for OwnedQueue {
    type Target = Queue;

    fn deref(&self) -> &Queue {
        // SAFETY: the queue is valid until `drop` destroys it.
        unsafe { Queue::from_raw(self.0.as_ptr()) }
    }
}

impl Drop for OwnedQueue {
    fn drop(&mut self) {
        // SAFETY: `new` allocated the queue, and destroying it waits for its work items first.
        unsafe { sys::destroy_workqueue(self.0.as_ptr()) };
    }
}
