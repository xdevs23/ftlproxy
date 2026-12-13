// SPDX-License-Identifier: GPL-2.0-only

use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};

use ftlproxy_wire::{DisplayToken, Errno, SessionId};
use kernel::alloc::flags::__GFP_ZERO;
use kernel::prelude::*;
use kernel::rbtree::{RBTree, RBTreeNodeReservation};

use crate::fence::{self, FenceRef};
use crate::sys;

#[repr(C)]
struct DisplayFence {
    fence: sys::dma_fence,
}

const _: () = assert!(core::mem::offset_of!(DisplayFence, fence) == 0);

#[repr(transparent)]
struct Ops(sys::dma_fence_ops);

// SAFETY: the operations table is never written.
unsafe impl Sync for Ops {}

// Separate ops table from `fence::PROXY_OPS` so `proxy_of` never mistakes a display release
// fence for a host queue fence.
static DISPLAY_OPS: Ops = Ops(sys::dma_fence_ops {
    get_driver_name: Some(driver_name),
    get_timeline_name: Some(timeline_name),
    release: Some(sys::ftlproxy_proxy_release),
    ..pin_init::zeroed()
});

unsafe extern "C" fn driver_name(_: *mut sys::dma_fence) -> *const c_char {
    crate::function::DRIVER_NAME.as_ptr().cast()
}

unsafe extern "C" fn timeline_name(_: *mut sys::dma_fence) -> *const c_char {
    c"display".as_ptr().cast()
}

pub(crate) fn new_fence(point: u64) -> Result<FenceRef> {
    let memory = KBox::<MaybeUninit<DisplayFence>>::new_uninit(GFP_KERNEL | __GFP_ZERO)?;
    let context = fence::context();
    let display = KBox::into_raw(memory).cast::<DisplayFence>();
    // SAFETY: `display` is newly allocated, zeroed, and does not move. `fence` is at offset 0 of
    // `DisplayFence`, matching `ftlproxy_proxy_release`, which frees it via RCU and drops the
    // module reference taken by `ftlproxy_proxy_hold_module`.
    unsafe {
        sys::ftlproxy_proxy_hold_module();
        sys::dma_fence_init64(
            &raw mut (*display).fence,
            &DISPLAY_OPS.0,
            ptr::null_mut(),
            context,
            point,
        );
        FenceRef::adopt(&raw mut (*display).fence).ok_or(ENOMEM)
    }
}

pub(crate) struct ChainNode(NonNull<sys::dma_fence_chain>);

// SAFETY: an unlinked chain node belongs exclusively to its owner until consumed or freed.
unsafe impl Send for ChainNode {}

impl ChainNode {
    pub(crate) fn new() -> Result<Self> {
        // SAFETY: the shim allocates a new chain node without preconditions.
        let raw = unsafe { sys::ftlproxy_dma_fence_chain_alloc() };
        NonNull::new(raw).map(Self).ok_or(ENOMEM)
    }

    fn into_raw(self) -> *mut sys::dma_fence_chain {
        let ptr = self.0.as_ptr();
        core::mem::forget(self);
        ptr
    }
}

impl Drop for ChainNode {
    fn drop(&mut self) {
        // SAFETY: the chain node was allocated by `ftlproxy_dma_fence_chain_alloc` and never
        // handed to `drm_syncobj_add_point`.
        unsafe { sys::ftlproxy_dma_fence_chain_free(self.0.as_ptr()) };
    }
}

pub(crate) struct SyncobjRef(NonNull<sys::drm_syncobj>);

// SAFETY: `drm_syncobj` reference counting and fence operations are internally synchronized.
unsafe impl Send for SyncobjRef {}

// SAFETY: `drm_syncobj` supports concurrent reads and updates from any thread.
unsafe impl Sync for SyncobjRef {}

impl SyncobjRef {
    /// # Safety
    ///
    /// `syncobj` is a valid `drm_syncobj` whose reference is transferred to this `SyncobjRef`.
    pub(crate) unsafe fn adopt(syncobj: NonNull<sys::drm_syncobj>) -> Self {
        Self(syncobj)
    }

    pub(crate) fn as_ptr(&self) -> *mut sys::drm_syncobj {
        self.0.as_ptr()
    }

    pub(crate) fn install(&self, fence: &FenceRef, point: u64, chain: Option<ChainNode>) {
        // SAFETY: `self.0` holds a live `drm_syncobj` reference, `fence` is a valid `dma_fence`,
        // and for `point > 0` `chain` transfers ownership of a freshly allocated `dma_fence_chain`
        // node to `drm_syncobj_add_point`.
        unsafe {
            match chain {
                Some(chain) => sys::drm_syncobj_add_point(
                    self.0.as_ptr(),
                    chain.into_raw(),
                    fence.as_ptr(),
                    point,
                ),
                None => sys::drm_syncobj_replace_fence(self.0.as_ptr(), fence.as_ptr()),
            }
        }
    }
}

impl Drop for SyncobjRef {
    fn drop(&mut self) {
        // SAFETY: `SyncobjRef` owns one reference on `self.0`.
        unsafe { sys::ftlproxy_syncobj_put(self.0.as_ptr()) };
    }
}

pub(crate) struct PendingWatch {
    session: SessionId,
    token: DisplayToken,
    point: u64,
    fence: FenceRef,
}

pub(crate) struct DisplayWatchRoom(RBTreeNodeReservation<u64, PendingWatch>);

impl DisplayWatchRoom {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self(RBTreeNodeReservation::new(GFP_KERNEL)?))
    }
}

pub(crate) struct DisplayWatches {
    next_id: u64,
    pending: RBTree<u64, PendingWatch>,
}

impl DisplayWatches {
    pub(crate) fn new() -> Self {
        Self {
            next_id: 1,
            pending: RBTree::new(),
        }
    }

    pub(crate) fn register(
        &mut self,
        session: SessionId,
        token: DisplayToken,
        point: u64,
        fence: FenceRef,
        room: DisplayWatchRoom,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let watch = PendingWatch {
            session,
            token,
            point,
            fence,
        };
        if let Some(replaced) = self.pending.insert(room.0.into_node(id, watch)) {
            replaced
                .to_key_value()
                .1
                .fence
                .signal(Err(Errno::ECANCELED));
        }
        id
    }

    pub(crate) fn signal(&mut self, session: SessionId, token: DisplayToken, point: u64) {
        self.settle(
            |watch| watch.session == session && watch.token == token && watch.point <= point,
            Ok(()),
        );
    }

    pub(crate) fn cancel_watch(&mut self, id: u64) {
        if let Some(watch) = self.pending.remove(&id) {
            watch.fence.signal(Err(Errno::ECANCELED));
        }
    }

    pub(crate) fn cancel_token(&mut self, session: SessionId, token: DisplayToken) {
        self.settle(
            |watch| watch.session == session && watch.token == token,
            Err(Errno::ECANCELED),
        );
    }

    pub(crate) fn cancel_session(&mut self, session: SessionId) {
        self.settle(|watch| watch.session == session, Err(Errno::ECANCELED));
    }

    pub(crate) fn cancel_all(&mut self) {
        let watches = core::mem::replace(&mut self.pending, RBTree::new());
        for watch in watches.values() {
            watch.fence.signal(Err(Errno::ECANCELED));
        }
    }

    fn settle(&mut self, matches: impl Fn(&PendingWatch) -> bool, result: Result<(), Errno>) {
        loop {
            let found = self
                .pending
                .iter()
                .find(|(_, watch)| matches(watch))
                .map(|(id, _)| *id);
            let Some(id) = found else {
                break;
            };
            if let Some(watch) = self.pending.remove(&id) {
                watch.fence.signal(result);
            }
        }
    }
}
