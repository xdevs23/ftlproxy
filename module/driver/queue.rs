// SPDX-License-Identifier: GPL-2.0-only

use core::marker::PhantomData;
use core::ptr::{self, NonNull};

use ftlproxy_wire::Queue;
use kernel::alloc::KVVec;
use kernel::error::to_result;
use kernel::page::{PAGE_SHIFT, PAGE_SIZE};
use kernel::prelude::*;

use crate::sys;

pub(crate) trait Buffers: Send {
    fn parts(&mut self) -> (&[u8], &mut [u8]);
}

pub(crate) struct Virtqueue<T> {
    raw: NonNull<sys::virtqueue>,
    _buffers: PhantomData<KBox<T>>,
}

// SAFETY: the queue is used by whoever has it, which the kernel allows from any thread.
unsafe impl<T: Send> Send for Virtqueue<T> {}

impl<T: Buffers> Virtqueue<T> {
    fn descriptors(&self) -> usize {
        usize::try_from(self.size()).unwrap_or(usize::MAX)
    }

    pub(crate) fn size(&self) -> u32 {
        // SAFETY: the queue is valid while it lives.
        unsafe { sys::virtqueue_get_vring_size(self.raw.as_ptr()) }
    }

    pub(crate) fn add(&mut self, buffers: KBox<T>) -> Result<(), (Error, KBox<T>)> {
        let token = KBox::into_raw(buffers);
        // SAFETY: the box is valid until `from_raw` owns it again, and the queue only reads the
        // addresses of its parts.
        let added = unsafe { self.add_token(token) };
        // SAFETY: on failure, the queue did not take the token.
        added.map_err(|error| (error, unsafe { KBox::from_raw(token) }))
    }

    /// # Safety
    ///
    /// `token` is a valid box, which the queue owns if this succeeds.
    unsafe fn add_token(&mut self, token: *mut T) -> Result {
        // SAFETY: the caller passes a valid box.
        let (read, write) = unsafe { &mut *token }.parts();
        let parts: [&[u8]; 2] = [read, write];
        let counts = parts.map(entries);
        let total = counts[0] + counts[1];
        let mut inline = [sys::scatterlist::default(); 2];
        let mut table: KVVec<sys::scatterlist>;
        let list = if total <= inline.len() {
            &mut inline[..total]
        } else {
            table = KVVec::from_elem(sys::scatterlist::default(), total, GFP_KERNEL)?;
            &mut table[..]
        };
        let (read_list, write_list) = list.split_at_mut(counts[0]);
        let mut lists: [*mut sys::scatterlist; 2] = [ptr::null_mut(); 2];
        let mut count = 0;
        for (list, part) in [(read_list, parts[0]), (write_list, parts[1])] {
            if part.is_empty() {
                continue;
            }
            // SAFETY: the list has an entry for each piece of the part.
            unsafe { fill(list, part) }?;
            lists[count] = list.as_mut_ptr();
            count += 1;
        }
        let readable = c_uint::from(!parts[0].is_empty());
        let writable = c_uint::from(!parts[1].is_empty());
        // SAFETY: the queue is valid and the caller has it to itself. The device gets the
        // readable list first, then the writable one, and the token back with them. The entries
        // describe the buffers of the box, which the device has until it returns the token, and
        // the queue copies them before the call returns. A table of indirect descriptors that the
        // kernel cannot allocate is no warning, since the call fails over to the descriptors of
        // the queue.
        let added = to_result(unsafe {
            sys::virtqueue_add_sgs(
                self.raw.as_ptr(),
                lists.as_mut_ptr(),
                readable,
                writable,
                token.cast(),
                sys::GFP_KERNEL | sys::__GFP_NOWARN,
            )
        });
        // SAFETY: the queue is valid and the caller has it to itself.
        let free = unsafe { (*self.raw.as_ptr()).num_free };
        match added {
            Err(error) if error == ENOSPC && free > 0 && total > self.descriptors() => Err(ENOMEM),
            added => added,
        }
    }

    pub(crate) fn kick(&mut self) {
        // SAFETY: the queue is valid and the caller has it to itself.
        unsafe { sys::virtqueue_kick(self.raw.as_ptr()) };
    }

    pub(crate) fn pop(&mut self) -> Option<(KBox<T>, u32)> {
        let raw = self.raw.as_ptr();
        loop {
            let mut written = 0;
            // SAFETY: the queue is valid and the caller has it to itself. Every token of the queue
            // is a box that `add` gave it, which the device returns once.
            unsafe {
                sys::virtqueue_disable_cb(raw);
                let token = sys::virtqueue_get_buf(raw, &mut written);
                if !token.is_null() {
                    return Some((KBox::from_raw(token.cast()), written));
                }
                if sys::virtqueue_enable_cb(raw) {
                    return None;
                }
            }
        }
    }

    /// # Safety
    ///
    /// The device of the queue was reset, so it uses no buffer of the queue any more.
    unsafe fn detach(&mut self, mut detached: impl FnMut(KBox<T>)) {
        loop {
            // SAFETY: the queue is valid and the caller has it to itself; the device was reset.
            let token = unsafe { sys::virtqueue_detach_unused_buf(self.raw.as_ptr()) };
            let Some(token) = NonNull::new(token) else {
                break;
            };
            // SAFETY: every token of the queue is a box that `add` gave it.
            detached(unsafe { KBox::from_raw(token.cast().as_ptr()) });
        }
    }
}

fn paged(bytes: &[u8]) -> bool {
    // SAFETY: the function only compares the address with the range of vmalloc memory.
    unsafe { sys::is_vmalloc_addr(bytes.as_ptr().cast()) }
}

fn entries(bytes: &[u8]) -> usize {
    let start = bytes.as_ptr().addr();
    match bytes.len() {
        0 => 0,
        len if paged(bytes) => ((start + len - 1) >> PAGE_SHIFT) - (start >> PAGE_SHIFT) + 1,
        _ => 1,
    }
}

/// # Safety
///
/// `bytes` live as long as the device may use the list.
unsafe fn fill(list: &mut [sys::scatterlist], bytes: &[u8]) -> Result {
    let start = bytes.as_ptr();
    if !paged(bytes) {
        let len = c_uint::try_from(bytes.len()).map_err(|_| EINVAL)?;
        // SAFETY: the bytes are in one physical piece, and the list has its one entry.
        unsafe { sys::sg_init_one(list.as_mut_ptr(), start.cast(), len) };
        return Ok(());
    }
    let count = c_uint::try_from(list.len()).map_err(|_| EINVAL)?;
    // SAFETY: the list has `count` entries.
    unsafe { sys::sg_init_table(list.as_mut_ptr(), count) };
    let mut done = 0;
    for entry in list.iter_mut() {
        let at = start.wrapping_add(done);
        let offset = at.addr() & (PAGE_SIZE - 1);
        let len = (PAGE_SIZE - offset).min(bytes.len() - done);
        // SAFETY: the address lies in the vmalloc memory of the bytes.
        let page = unsafe { sys::vmalloc_to_page(at.cast()) };
        let in_page = |value: usize| c_uint::try_from(value).map_err(|_| EINVAL);
        // SAFETY: the entry is valid, and the part of the page is the one of the bytes at `at`.
        unsafe { sys::ftlproxy_sg_set_page(entry, page, in_page(len)?, in_page(offset)?) };
        done += len;
    }
    Ok(())
}

pub(crate) struct Queues<R, E> {
    vdev: NonNull<sys::virtio_device>,
    pub(crate) requests: Virtqueue<R>,
    pub(crate) events: Virtqueue<E>,
}

// SAFETY: the queues and the device are used by whoever has the queues, which the kernel allows
// from any thread.
unsafe impl<R: Send, E: Send> Send for Queues<R, E> {}

impl<R: Buffers, E: Buffers> Queues<R, E> {
    /// # Safety
    ///
    /// `vdev` is a valid device that its driver probes or restores, which has no queues, and which
    /// outlives the queues.
    pub(crate) unsafe fn find(
        vdev: NonNull<sys::virtio_device>,
        returned: unsafe extern "C" fn(*mut sys::virtqueue),
    ) -> Result<Self> {
        let mut found = [ptr::null_mut(); Queue::ALL.len()];
        let mut info = Queue::ALL.map(|queue| sys::virtqueue_info {
            name: queue.name().as_ptr().cast(),
            callback: Some(returned),
            ctx: false,
        });
        // SAFETY: the device is valid, and the arrays have one entry for each queue.
        to_result(unsafe {
            sys::ftlproxy_virtio_find_vqs(
                vdev.as_ptr(),
                Queue::ALL.len() as c_uint,
                found.as_mut_ptr(),
                info.as_mut_ptr(),
            )
        })?;
        let queue = |queue: Queue| -> Result<NonNull<sys::virtqueue>> {
            NonNull::new(found[usize::from(queue.index())]).ok_or(ENODEV)
        };
        Ok(Queues {
            vdev,
            requests: Virtqueue {
                raw: queue(Queue::Requests)?,
                _buffers: PhantomData,
            },
            events: Virtqueue {
                raw: queue(Queue::Events)?,
                _buffers: PhantomData,
            },
        })
    }

    pub(crate) fn ready(&mut self) {
        // SAFETY: the device is valid, and its queues are set up.
        unsafe { sys::ftlproxy_virtio_device_ready(self.vdev.as_ptr()) };
    }

    pub(crate) fn delete(mut self, requests: impl FnMut(KBox<R>), events: impl FnMut(KBox<E>)) {
        let vdev = self.vdev.as_ptr();
        // SAFETY: the device is valid while it has queues. After the reset it uses no buffer, and
        // the interrupt handlers of the queues have ended.
        unsafe {
            sys::virtio_reset_device(vdev);
            self.requests.detach(requests);
            self.events.detach(events);
        }
        // SAFETY: the device is valid and has no buffer left on its queues.
        unsafe {
            if let Some(del_vqs) = (*(*vdev).config).del_vqs {
                del_vqs(vdev);
            }
        }
    }
}
