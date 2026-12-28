// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The sync entries of `VM_BIND` and `EXEC`, after `sync_find_fence` and
//! `nouveau_job_fence_attach_prepare` in `drivers/gpu/drm/nouveau/nouveau_sched.c`. A submission
//! has one array of entries that it waits for and one of entries that it signals.

use ftlproxy_core::walk::{
    Rule, Signal, SignalSyncs, SubmittedWork, SyncUse, Syncs, Visitor, WaitSyncs, Walk,
};
use ftlproxy_uapi_nouveau::{
    DRM_NOUVEAU_SYNC_SYNCOBJ, DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ, DRM_NOUVEAU_SYNC_TYPE_MASK,
    DrmNouveauSync,
};

use crate::Refusal;

/// The walk of an entry of the array of syncs that a submission waits for.
pub struct SyncWait;

/// The walk of an entry of the array of syncs that a submission signals.
pub struct SyncSignal;

fn walk_sync<V: Visitor>(
    s: &mut DrmNouveauSync,
    v: &mut V,
    sync_use: SyncUse,
    unknown_type: &'static dyn Rule,
) -> Result<(), V::Error> {
    if s.flags & !DRM_NOUVEAU_SYNC_TYPE_MASK != 0 {
        return v.deny(&Refusal::UnknownFlag);
    }
    if !matches!(
        s.flags,
        DRM_NOUVEAU_SYNC_SYNCOBJ | DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ
    ) {
        return v.deny(unknown_type);
    }
    // `dma_fence_chain_find_seqno` in drivers/dma-buf/dma-fence-chain.c of Linux 7.3.5 leaves the
    // fence of the syncobj for point 0, so a wait for point 0 of a timeline waits as a wait for a
    // binary syncobj does, checked 2026-12-18.
    let timeline_point = s.flags == DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ
        && (sync_use == SyncUse::Signal || s.timeline_value != 0);
    if timeline_point {
        v.syncobj(&mut s.handle, Some(&mut s.timeline_value), sync_use)?;
    } else {
        v.syncobj(&mut s.handle, None, sync_use)?;
        v.scalar(&mut s.timeline_value)?;
    }
    v.scalar(&mut s.flags)
}

fn timeline_entry(handle: u32, point: u64) -> DrmNouveauSync {
    DrmNouveauSync {
        flags: DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ,
        handle,
        timeline_value: point,
    }
}

impl Walk for SyncWait {
    type Struct = DrmNouveauSync;

    fn walk<V: Visitor>(s: &mut DrmNouveauSync, v: &mut V) -> Result<(), V::Error> {
        walk_sync(s, v, SyncUse::Wait, &Refusal::UnknownWaitType)
    }
}

impl Syncs for SyncWait {
    const MAX_ENTRIES: Option<u32> = None;

    fn check(_: &DrmNouveauSync, _: SubmittedWork) -> Result<(), &'static dyn Rule> {
        Ok(())
    }
}

impl WaitSyncs for SyncWait {
    fn wait_on_queue(queue: u32, point: u64) -> DrmNouveauSync {
        timeline_entry(queue, point)
    }
}

impl Walk for SyncSignal {
    type Struct = DrmNouveauSync;

    fn walk<V: Visitor>(s: &mut DrmNouveauSync, v: &mut V) -> Result<(), V::Error> {
        walk_sync(s, v, SyncUse::Signal, &Refusal::UnknownSignalType)
    }
}

impl Syncs for SyncSignal {
    const MAX_ENTRIES: Option<u32> = None;

    fn check(_: &DrmNouveauSync, _: SubmittedWork) -> Result<(), &'static dyn Rule> {
        Ok(())
    }
}

impl SignalSyncs for SyncSignal {
    fn signal(signal: Signal) -> Result<DrmNouveauSync, &'static dyn Rule> {
        match signal {
            Signal::Timeline { handle, point } => Ok(timeline_entry(handle, point)),
            Signal::UserFence { .. } => Err(&Refusal::UserFenceSignal),
        }
    }
}
