// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The sync entries of `EXEC` and `VM_BIND`, after `xe_sync_entry_parse` in
//! `drivers/gpu/drm/xe/xe_sync.c` of Linux 7.2.9.

use ftlproxy_core::walk::{Completion, Rule, Signal, SubmittedWork, SyncUse, Syncs, Visitor, Walk};
use ftlproxy_uapi_xe::{
    DRM_XE_MAX_SYNCS, DRM_XE_SYNC_FLAG_SIGNAL, DRM_XE_SYNC_TYPE_SYNCOBJ,
    DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ, DRM_XE_SYNC_TYPE_USER_FENCE, DrmXeSync,
};

use crate::Refusal;

/// xe refuses an address with any of the low three bits set, by `xe_sync_entry_parse` in
/// `drivers/gpu/drm/xe/xe_sync.c` and `xe_wait_user_fence_ioctl` in
/// `drivers/gpu/drm/xe/xe_wait_user_fence.c` of Linux 7.2.9, read 2026-11-27.
pub(crate) const USER_FENCE_ALIGNMENT: u64 = 8;

/// The walk of `DrmXeSync`.
pub struct Sync;

impl Walk for Sync {
    type Struct = DrmXeSync;

    fn walk<V: Visitor>(s: &mut DrmXeSync, v: &mut V) -> Result<(), V::Error> {
        v.must_be_zero(&s.extensions)?;
        if s.flags & !DRM_XE_SYNC_FLAG_SIGNAL != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        let sync_use = if s.flags == DRM_XE_SYNC_FLAG_SIGNAL {
            SyncUse::Signal
        } else {
            SyncUse::Wait
        };
        v.scalar(&mut s.flags)?;
        match s.type_ {
            DRM_XE_SYNC_TYPE_SYNCOBJ | DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ => {
                let [handle, rest]: &mut [u32; 2] =
                    zerocopy::transmute_mut!(&mut s.anon_1.bindgen_union_field);
                if *rest != 0 {
                    return v.deny(&Refusal::SyncHandle);
                }
                if s.type_ == DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ {
                    if s.timeline_value == 0 {
                        return v.deny(&Refusal::TimelinePoint);
                    }
                    v.syncobj(handle, Some(&mut s.timeline_value), sync_use)?;
                } else {
                    v.syncobj(handle, None, sync_use)?;
                    v.scalar(&mut s.timeline_value)?;
                }
            }
            DRM_XE_SYNC_TYPE_USER_FENCE => {
                if sync_use == SyncUse::Wait {
                    return v.deny(&Refusal::UserFenceWait);
                }
                let [addr] = &mut s.anon_1.bindgen_union_field;
                if !addr.is_multiple_of(USER_FENCE_ALIGNMENT) {
                    return v.deny(&Refusal::UserFenceAlignment);
                }
                v.user_fence(addr, &mut s.timeline_value)?;
            }
            _ => return v.deny(&Refusal::UnknownValue),
        }
        v.scalar(&mut s.type_)?;
        v.reserved(&s.reserved)
    }
}

impl Syncs for Sync {
    const MAX_HOST_SYNCS: Option<u32> = Some(DRM_XE_MAX_SYNCS - 1);

    fn check(s: &DrmXeSync, work: SubmittedWork) -> Result<(), &'static dyn Rule> {
        let signal = s.flags == DRM_XE_SYNC_FLAG_SIGNAL;
        let user_fence = s.type_ == DRM_XE_SYNC_TYPE_USER_FENCE;
        let completion = match work {
            SubmittedWork::Exec { completion, .. } => completion,
            SubmittedWork::Bind {
                completion, empty, ..
            } => {
                if empty && (user_fence || !signal) {
                    return Err(&Refusal::EmptyBindSync);
                }
                completion
            }
        };
        if completion == Some(Completion::UserFence) && signal && !user_fence {
            return Err(&Refusal::LongRunningSignal);
        }
        Ok(())
    }

    fn signal(signal: Signal) -> DrmXeSync {
        let mut sync = DrmXeSync {
            flags: DRM_XE_SYNC_FLAG_SIGNAL,
            ..Default::default()
        };
        match signal {
            Signal::Timeline { handle, point } => {
                sync.type_ = DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ;
                let halves: &mut [u32; 2] =
                    zerocopy::transmute_mut!(&mut sync.anon_1.bindgen_union_field);
                *halves = [handle, 0];
                sync.timeline_value = point;
            }
            Signal::UserFence { addr, value } => {
                sync.type_ = DRM_XE_SYNC_TYPE_USER_FENCE;
                sync.anon_1.bindgen_union_field = [addr];
                sync.timeline_value = value;
            }
        }
        sync
    }

    fn wait_on_queue(queue: u32, point: u64) -> DrmXeSync {
        let handle = queue;
        let mut sync = Sync::signal(Signal::Timeline { handle, point });
        sync.flags = 0;
        sync
    }
}
