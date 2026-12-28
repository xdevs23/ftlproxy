// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU64;

use ftlproxy_core::walk::Completion;
use ftlproxy_file_vm_stand_in::uapi::{IOCTL_SPLIT_SUBMIT, SplitSubmit, SyncPoint};
use ftlproxy_guest::Submitted;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::Fence;
use zerocopy::{FromBytes, IntoBytes};

use super::FileVmSetup;
use crate::memory_tests::{CREATOR, POINT, QUEUE, queue_id};
use crate::tests::BASE;

#[test]
fn a_split_submission_sends_only_waits_on_host_fences_and_the_guest_signals_the_syncobjs() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let queue = setup.queue().unwrap();
    let host_fence = Fence {
        queue: queue_id(7),
        point: NonZeroU64::new(3).unwrap(),
    };
    assert_eq!(setup.file.pending.insert(11, host_fence), None);
    let waits = [
        SyncPoint {
            handle: 10,
            pad: 0,
            point: 4,
        },
        SyncPoint {
            handle: 11,
            pad: 0,
            point: 2,
        },
    ];
    let signals = [SyncPoint {
        handle: 20,
        pad: 0,
        point: 1,
    }];
    let input = SplitSubmit {
        queue,
        num_waits: 2,
        waits: setup.write_at(0, &waits),
        num_signals: 1,
        pad: 0,
        signals: setup.write_at(0x100, &signals),
        address: 0x10_0000,
    };
    let mut split = input;
    setup.forward(IOCTL_SPLIT_SUBMIT, &mut split).unwrap();

    let sent = setup.host.sent.last().unwrap();
    let sent_split = SplitSubmit::read_from_bytes(&sent.args).unwrap();
    assert_eq!(
        (sent_split.num_waits, sent_split.num_signals),
        (1, 0),
        "the guest sends the wait on a host fence to the host and signals the syncobjs itself"
    );
    let host_wait = SyncPoint {
        handle: 7,
        pad: 0,
        point: 3,
    };
    assert_eq!(sent.segments, [host_wait.as_bytes().to_vec()]);
    assert_eq!(setup.file.waited, [(10, Some(4))]);
    assert_eq!(setup.file.signalled, [(20, Some(1))]);
    let running = Submitted::Running {
        session: CREATOR,
        fence: Fence {
            queue: queue_id(QUEUE),
            point: NonZeroU64::new(POINT).unwrap(),
        },
    };
    assert_eq!(setup.file.signalled_with, Some(running));
    assert_eq!(
        split, input,
        "the caller gets back the counts and addresses that it passed"
    );
}

#[test]
fn a_split_submission_with_an_unreadable_signal_array_fails_before_the_guest_waits() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let queue = setup.queue().unwrap();
    setup.host.sent.clear();
    let wait = SyncPoint {
        handle: 10,
        pad: 0,
        point: 4,
    };
    let mut split = SplitSubmit {
        queue,
        num_waits: 1,
        waits: setup.write_at(0, &[wait]),
        num_signals: 1,
        pad: 0,
        signals: BASE - 0x100,
        address: 0x10_0000,
    };

    assert_eq!(
        setup.forward(IOCTL_SPLIT_SUBMIT, &mut split),
        Err(Errno::EFAULT)
    );
    assert_eq!(setup.file.waited, []);
    assert!(setup.host.sent.is_empty());
}
