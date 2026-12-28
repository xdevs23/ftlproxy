// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::walk::{Signal, SignalSyncs, SyncUse, WaitSyncs};
use ftlproxy_uapi_nouveau::{
    DRM_NOUVEAU_SYNC_SYNCOBJ, DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ, DrmNouveauSync,
};
use ftlproxy_wire::Errno;

use super::{Seen, bytes_of, refusal, walked};
use crate::Refusal;
use crate::sync::{SyncSignal, SyncWait};

fn sync(flags: u32, handle: u32, timeline_value: u64) -> DrmNouveauSync {
    DrmNouveauSync {
        flags,
        handle,
        timeline_value,
    }
}

#[test]
fn a_binary_syncobj_has_no_point_and_its_value_passes_through() {
    let binary = sync(DRM_NOUVEAU_SYNC_SYNCOBJ, 5, 9);
    assert_eq!(
        walked::<SyncWait>(binary),
        [
            Seen::Syncobj(5, None, SyncUse::Wait),
            Seen::Scalar,
            Seen::Scalar
        ]
    );
    assert_eq!(
        walked::<SyncSignal>(binary),
        [
            Seen::Syncobj(5, None, SyncUse::Signal),
            Seen::Scalar,
            Seen::Scalar
        ]
    );
}

#[test]
fn a_timeline_syncobj_names_its_point() {
    let timeline = sync(DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ, 5, 9);
    assert_eq!(
        walked::<SyncWait>(timeline),
        [Seen::Syncobj(5, Some(9), SyncUse::Wait), Seen::Scalar]
    );
    assert_eq!(
        walked::<SyncSignal>(timeline),
        [Seen::Syncobj(5, Some(9), SyncUse::Signal), Seen::Scalar]
    );
}

#[test]
fn a_wait_for_point_zero_waits_as_for_a_binary_syncobj_and_a_signal_of_it_keeps_the_point() {
    let zero = sync(DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ, 5, 0);
    assert_eq!(
        walked::<SyncWait>(zero),
        [
            Seen::Syncobj(5, None, SyncUse::Wait),
            Seen::Scalar,
            Seen::Scalar
        ]
    );
    assert_eq!(
        walked::<SyncSignal>(zero),
        [Seen::Syncobj(5, Some(0), SyncUse::Signal), Seen::Scalar]
    );
}

#[test]
fn an_unknown_type_fails_a_wait_and_a_signal_with_the_errors_of_nouveau() {
    let unknown = sync(2, 5, 0);
    assert_eq!(
        refusal::<SyncWait>(unknown),
        (Refusal::UnknownWaitType, Errno::EOPNOTSUPP)
    );
    assert_eq!(
        refusal::<SyncSignal>(unknown),
        (Refusal::UnknownSignalType, Errno::EINVAL)
    );
    let flagged = sync(DRM_NOUVEAU_SYNC_SYNCOBJ | 1 << 4, 5, 0);
    assert_eq!(
        refusal::<SyncWait>(flagged),
        (Refusal::UnknownFlag, Errno::EINVAL)
    );
}

#[test]
fn the_entries_that_the_host_adds_are_timeline_points_and_a_user_fence_has_no_entry() {
    let expected = bytes_of(&sync(DRM_NOUVEAU_SYNC_TIMELINE_SYNCOBJ, 3, 7));
    assert_eq!(bytes_of(&SyncWait::wait_on_queue(3, 7)), expected);
    let timeline = SyncSignal::signal(Signal::Timeline {
        handle: 3,
        point: 7,
    });
    assert_eq!(timeline.map(|entry| bytes_of(&entry)).ok(), Some(expected));
    let fence = SyncSignal::signal(Signal::UserFence { addr: 0, value: 1 });
    let refused = fence
        .err()
        .and_then(|rule| rule.downcast::<Refusal>().copied());
    assert_eq!(refused, Some(Refusal::UserFenceSignal));
}
