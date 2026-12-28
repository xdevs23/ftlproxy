// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::walk::{Completion, Signal, SubmittedWork, SyncUse, Syncs};
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;

use super::{Seen, refuses, walked};
use crate::Refusal;
use crate::sync::Sync;

#[test]
fn a_bind_without_operations_only_signals_and_a_long_running_vm_signals_no_syncobj() {
    let signal = DRM_XE_SYNC_FLAG_SIGNAL;
    let bind = |completion, empty| SubmittedWork::Bind {
        queue: None,
        completion,
        empty,
    };
    let syncobj = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, signal, 5);
    let wait = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 5);
    let fence = sync(DRM_XE_SYNC_TYPE_USER_FENCE, signal, 0x1000);
    let empty = bind(Some(Completion::Syncobj), true);
    assert!(Sync::check(&syncobj, empty).is_ok());
    for refused in [wait, fence] {
        let rule = Sync::check(&refused, empty).unwrap_err();
        assert_eq!(rule.downcast(), Some(&Refusal::EmptyBindSync));
    }
    let long_running = bind(Some(Completion::UserFence), false);
    let rule = Sync::check(&syncobj, long_running).unwrap_err();
    assert_eq!(rule.downcast(), Some(&Refusal::LongRunningSignal));
    assert_eq!(rule.errno(), Errno::EOPNOTSUPP);
    assert!(Sync::check(&fence, long_running).is_ok());
    assert!(Sync::check(&wait, long_running).is_ok());
    let exec = SubmittedWork::Exec {
        queue: 4,
        completion: Some(Completion::UserFence),
        writes_user_fences: Some(true),
    };
    let rule = Sync::check(&syncobj, exec).unwrap_err();
    assert_eq!(rule.downcast(), Some(&Refusal::LongRunningSignal));
    assert!(Sync::check(&fence, exec).is_ok());
}

fn sync(type_: u32, flags: u32, handle: u64) -> DrmXeSync {
    let mut sync = DrmXeSync {
        type_,
        flags,
        timeline_value: 9,
        ..Default::default()
    };
    sync.anon_1.bindgen_union_field = [handle];
    sync
}

#[test]
fn sync_entries_say_what_they_wait_for_and_signal() {
    let signal = DRM_XE_SYNC_FLAG_SIGNAL;
    let timeline = walked::<Sync>(sync(DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ, 0, 5));
    assert!(timeline.contains(&Seen::Syncobj(5, Some(9), SyncUse::Wait)));
    let binary = walked::<Sync>(sync(DRM_XE_SYNC_TYPE_SYNCOBJ, signal, 5));
    assert!(binary.contains(&Seen::Syncobj(5, None, SyncUse::Signal)));
    let fence = walked::<Sync>(sync(DRM_XE_SYNC_TYPE_USER_FENCE, signal, 0x1000));
    assert!(fence.contains(&Seen::UserFence(0x1000, 9)));

    let syncobj = DRM_XE_SYNC_TYPE_SYNCOBJ;
    assert!(refuses::<Sync>(
        sync(syncobj, 0, 1 << 32),
        Refusal::SyncHandle
    ));
    assert!(refuses::<Sync>(sync(syncobj, 2, 5), Refusal::UnknownFlag));
    assert!(refuses::<Sync>(sync(3, 0, 5), Refusal::UnknownValue));
    let wait = sync(DRM_XE_SYNC_TYPE_USER_FENCE, 0, 0x1000);
    assert!(refuses::<Sync>(wait, Refusal::UserFenceWait));
    let unaligned = sync(DRM_XE_SYNC_TYPE_USER_FENCE, signal, 0x1004);
    assert!(refuses::<Sync>(unaligned, Refusal::UserFenceAlignment));
    let point_0 = DrmXeSync {
        timeline_value: 0,
        ..sync(DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ, 0, 5)
    };
    assert!(refuses::<Sync>(point_0, Refusal::TimelinePoint));
}

#[test]
fn the_signals_of_a_host_walk_as_signals() {
    let timeline = Sync::signal_entry(Signal::Timeline {
        handle: 6,
        point: 41,
    });
    assert!(walked::<Sync>(timeline).contains(&Seen::Syncobj(6, Some(41), SyncUse::Signal)));
    let fence = Sync::signal_entry(Signal::UserFence {
        addr: 0x7f00_0000,
        value: 1,
    });
    assert!(walked::<Sync>(fence).contains(&Seen::UserFence(0x7f00_0000, 1)));
}
