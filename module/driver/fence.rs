// SPDX-License-Identifier: GPL-2.0-only

use core::mem::MaybeUninit;
use core::num::NonZeroU64;
use core::ptr::{self, NonNull};

use ftlproxy_guest::timeline::{self, Behind, Timeline, WaitChoice};
use ftlproxy_wire::session::{Fence, QueueId};
use ftlproxy_wire::{Errno, SessionId};
use kernel::alloc::flags::__GFP_ZERO;
use kernel::prelude::*;
use kernel::rbtree::{RBTree, RBTreeNodeReservation};

use crate::errno::error;
use crate::sys;

pub(crate) struct FenceRef(NonNull<sys::dma_fence>);

// SAFETY: the kernel counts the references of a fence atomically, and any thread may drop the
// last one.
unsafe impl Send for FenceRef {}

impl FenceRef {
    pub(crate) fn stub() -> FenceRef {
        // SAFETY: the stub fence is valid; the call takes a reference of it.
        let stub = unsafe { sys::dma_fence_get_stub() };
        // SAFETY: the stub fence is never null.
        FenceRef(unsafe { NonNull::new_unchecked(stub) })
    }

    /// # Safety
    ///
    /// `fence` is null or a fence that the caller has a reference of.
    pub(crate) unsafe fn adopt(fence: *mut sys::dma_fence) -> Option<FenceRef> {
        NonNull::new(fence).map(FenceRef)
    }

    pub(crate) fn as_ptr(&self) -> *mut sys::dma_fence {
        self.0.as_ptr()
    }

    pub(crate) fn signal(&self, result: Result<(), Errno>) {
        let error = result.err().map_or(0, |errno| error(errno).to_errno());
        // SAFETY: the fence is valid while the reference exists, and every fence signals once, as
        // it leaves the track or watch table or never enters it.
        unsafe { sys::ftlproxy_dma_fence_signal(self.as_ptr(), error) };
    }
}

impl Clone for FenceRef {
    fn clone(&self) -> FenceRef {
        // SAFETY: `self` exists for the whole call, so the fence is valid while the call takes
        // another reference of it.
        unsafe { sys::ftlproxy_dma_fence_get(self.as_ptr()) };
        FenceRef(self.0)
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        // SAFETY: the reference is one of the fence's.
        unsafe { sys::ftlproxy_dma_fence_put(self.as_ptr()) };
    }
}

#[repr(C)]
struct Proxy {
    fence: sys::dma_fence,
    link_id: u64,
    session: SessionId,
    queue: QueueId,
}

pub(crate) struct ProxyRoom {
    proxy: KBox<MaybeUninit<Proxy>>,
    node: RBTreeNodeReservation<u64, FenceRef>,
}

impl ProxyRoom {
    pub(crate) fn new() -> Result<ProxyRoom, Errno> {
        let proxy = KBox::new_uninit(GFP_KERNEL | __GFP_ZERO);
        Ok(ProxyRoom {
            proxy: proxy.map_err(|_| Errno::ENOMEM)?,
            node: RBTreeNodeReservation::new(GFP_KERNEL).map_err(|_| Errno::ENOMEM)?,
        })
    }
}

#[repr(transparent)]
struct Ops(sys::dma_fence_ops);

// SAFETY: the operations are never written.
unsafe impl Sync for Ops {}

static PROXY_OPS: Ops = Ops(sys::dma_fence_ops {
    get_driver_name: Some(driver_name),
    get_timeline_name: Some(timeline_name),
    release: Some(sys::ftlproxy_proxy_release),
    ..pin_init::zeroed()
});

unsafe extern "C" fn driver_name(_: *mut sys::dma_fence) -> *const c_char {
    crate::function::DRIVER_NAME.as_ptr().cast()
}

unsafe extern "C" fn timeline_name(_: *mut sys::dma_fence) -> *const c_char {
    c"queue".as_ptr().cast()
}

pub(crate) struct Track {
    timeline: Timeline,
    context: u64,
    pending: RBTree<u64, FenceRef>,
}

pub(crate) fn context() -> u64 {
    // SAFETY: the call has no precondition.
    unsafe { sys::dma_fence_context_alloc(1) }
}

fn make_proxy(
    memory: KBox<MaybeUninit<Proxy>>,
    context: u64,
    link_id: u64,
    session: SessionId,
    fence: Fence,
) -> FenceRef {
    let proxy = KBox::into_raw(memory).cast::<Proxy>();
    // SAFETY: the proxy is new and zeroed, and does not move. Its parts are set up here,
    // the fence by the kernel, which gives it the lock inside the fence. From here on the
    // reference count of the fence frees its memory, and the release of the fence drops the
    // reference of the module.
    unsafe {
        sys::ftlproxy_proxy_hold_module();
        (&raw mut (*proxy).link_id).write(link_id);
        (&raw mut (*proxy).session).write(session);
        (&raw mut (*proxy).queue).write(fence.queue);
        sys::dma_fence_init64(
            &raw mut (*proxy).fence,
            &PROXY_OPS.0,
            ptr::null_mut(),
            context,
            fence.point.get(),
        );
        FenceRef(NonNull::new_unchecked(&raw mut (*proxy).fence))
    }
}

pub(crate) fn ended_proxy(
    context: u64,
    link_id: u64,
    session: SessionId,
    fence: Fence,
    room: ProxyRoom,
    errno: Errno,
) -> FenceRef {
    let proxy = make_proxy(room.proxy, context, link_id, session, fence);
    proxy.signal(Err(errno));
    proxy
}

impl Track {
    pub(crate) fn new() -> Track {
        Track {
            timeline: Timeline::default(),
            context: context(),
            pending: RBTree::new(),
        }
    }

    pub(crate) fn proxy(
        &mut self,
        link_id: u64,
        session: SessionId,
        fence: Fence,
        room: ProxyRoom,
    ) -> FenceRef {
        let point = fence.point.get();
        let ProxyRoom { proxy, node } = room;
        let proxy = make_proxy(proxy, self.context, link_id, session, fence);
        match self.timeline.signals(point) {
            Some(result) => proxy.signal(result),
            None => {
                self.pending.insert(node.into_node(point, proxy.clone()));
            }
        }
        proxy
    }

    pub(crate) fn submit(&mut self, point: u64) {
        self.timeline.submit(point);
    }

    pub(crate) fn idle(&self) -> bool {
        self.timeline.idle()
    }

    pub(crate) fn signals(&self, point: u64) -> Option<Result<(), Errno>> {
        self.timeline.signals(point)
    }

    pub(crate) fn complete(&mut self, point: u64) {
        self.timeline.complete(point);
        self.settle();
    }

    pub(crate) fn end(&mut self, errno: Errno) {
        self.timeline.end(errno);
        self.settle();
    }

    fn settle(&mut self) {
        loop {
            let Some(point) = self.pending.keys().next().copied() else {
                break;
            };
            let Some(result) = self.timeline.signals(point) else {
                break;
            };
            if let Some(proxy) = self.pending.remove(&point) {
                proxy.signal(result);
            }
        }
    }
}

pub(crate) fn classify(head: &FenceRef, link_id: u64, session: SessionId) -> Option<Fence> {
    let chain = Chain {
        // SAFETY: the head is valid while the reference exists; the call takes a reference of it.
        head: unsafe { sys::ftlproxy_dma_fence_get(head.as_ptr()) },
        link_id,
    };
    timeline::host_wait(session, chain)
}

pub(crate) fn classify_any(head: &FenceRef, link_id: u64) -> WaitChoice {
    let chain = Chain {
        // SAFETY: the head is valid while the reference exists; the call takes a reference of it.
        head: unsafe { sys::ftlproxy_dma_fence_get(head.as_ptr()) },
        link_id,
    };
    timeline::host_wait_any(chain)
}

struct Chain {
    head: *mut sys::dma_fence,
    link_id: u64,
}

impl Iterator for Chain {
    type Item = Behind;

    fn next(&mut self) -> Option<Behind> {
        if self.head.is_null() {
            return None;
        }
        // SAFETY: the walk has a reference of the link, which has a reference of its fence.
        let fence = unsafe { sys::ftlproxy_dma_fence_chain_contained(self.head) };
        // SAFETY: as above.
        let open = !unsafe { sys::ftlproxy_dma_fence_is_signaled(fence) };
        let behind = Behind {
            point: proxy_of(fence, self.link_id),
            open,
        };
        // SAFETY: the walk has a reference of the link, which it drops, and takes one of the
        // next link that it returns.
        self.head = unsafe { sys::dma_fence_chain_walk(self.head) };
        Some(behind)
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        if !self.head.is_null() {
            // SAFETY: the walk has a reference of the link.
            unsafe { sys::ftlproxy_dma_fence_put(self.head) };
        }
    }
}

fn proxy_of(fence: *mut sys::dma_fence, link_id: u64) -> Option<(SessionId, Fence)> {
    // SAFETY: the caller has a reference of the fence. The kernel may clear the operations of a
    // fence as it signals, so they are read once.
    let ops = unsafe { core::ptr::read_volatile(&raw const (*fence).ops) };
    if ops != &raw const PROXY_OPS.0 {
        return None;
    }
    let proxy = fence.cast::<Proxy>();
    // SAFETY: a fence with the operations of a proxy is the start of a proxy, whose parts never
    // change after it was made.
    let (owner_link, session, queue, seqno) = unsafe {
        (
            (*proxy).link_id,
            (*proxy).session,
            (*proxy).queue,
            (*fence).seqno,
        )
    };
    if owner_link != link_id {
        return None;
    }
    let point = NonZeroU64::new(seqno)?;
    Some((session, Fence { queue, point }))
}
