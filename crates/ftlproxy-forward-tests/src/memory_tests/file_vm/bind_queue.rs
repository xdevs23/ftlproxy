// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU64;
use std::collections::BTreeSet;

use ftlproxy_core::walk::Completion;
use ftlproxy_file_vm_stand_in::uapi::{AsyncVa, IOCTL_ASYNC_VA, SyncPoint, VaOp};
use ftlproxy_guest::Submitted;
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Fence, QueueId, SessionVm};
use zerocopy::FromBytes;

use super::{FileVmSetup, map, unmap};
use crate::memory_tests::{BIND_POINT, BIND_QUEUE, CREATOR, FIRST_ID, QUEUE, id, queue_id};

impl FileVmSetup {
    fn write_async_va(&mut self, ops: &[VaOp], signals: &[SyncPoint]) -> AsyncVa {
        AsyncVa {
            num_ops: u32::try_from(ops.len()).unwrap(),
            ops: self.write_at(0, ops),
            num_signals: u32::try_from(signals.len()).unwrap(),
            signals: self.write_at(0x100, signals),
            ..AsyncVa::default()
        }
    }

    fn async_va(&mut self, ops: &[VaOp], signals: &[SyncPoint]) -> Result<(), Errno> {
        let mut va = self.write_async_va(ops, signals);
        self.forward(IOCTL_ASYNC_VA, &mut va)
    }

    fn bind_queue(&self) -> Option<QueueId> {
        self.file.vms[&SessionVm::OfFile].bind_queue
    }

    fn async_va_sent(&self) -> bool {
        self.sent_commands().contains(&ioc_nr(IOCTL_ASYNC_VA))
    }
}

fn signal(handle: u32) -> SyncPoint {
    SyncPoint {
        handle,
        pad: 0,
        point: 1,
    }
}

#[test]
fn the_first_asynchronous_bind_into_the_vm_of_the_file_requests_the_default_bind_queue_once() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let object = setup.create(0);
    assert_eq!(setup.bind_queue(), None);

    let input = setup.write_async_va(&[map(object, 0x10_0000)], &[signal(20)]);
    let mut va = input;
    setup.forward(IOCTL_ASYNC_VA, &mut va).unwrap();

    let bind_queue = queue_id(BIND_QUEUE);
    assert_eq!(setup.host.bind_queue_requests, 1);
    assert_eq!(setup.bind_queue(), Some(bind_queue));
    assert_eq!(setup.file.bind_queues, BTreeSet::from([bind_queue]));
    assert!(
        setup.file.queues.is_empty(),
        "the file does not expose the default bind queue as a user queue"
    );
    let sent = AsyncVa::read_from_bytes(&setup.host.sent.last().unwrap().args).unwrap();
    assert_eq!(
        (sent.num_ops, sent.num_signals),
        (1, 0),
        "the guest signals the syncobjs itself"
    );
    assert_eq!(setup.file.signalled, [(20, Some(1))]);
    let running = Submitted::Running {
        session: CREATOR,
        fence: Fence {
            queue: bind_queue,
            point: NonZeroU64::new(BIND_POINT).unwrap(),
        },
    };
    assert_eq!(setup.file.signalled_with, Some(running));
    assert_eq!(setup.bound(), [Some(id(FIRST_ID))]);
    assert_eq!(
        va, input,
        "the caller gets back the counts and addresses that it passed"
    );

    setup.async_va(&[unmap(0x10_0000)], &[]).unwrap();
    assert_eq!(
        setup.host.bind_queue_requests, 1,
        "the next bind uses the bind queue that the file recorded"
    );
    assert_eq!(setup.file.bind_queues, BTreeSet::from([bind_queue]));
    assert_eq!(setup.bound(), []);
}

#[test]
fn the_request_for_the_default_bind_queue_before_a_bind_without_operations_is_serialized() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    setup.async_va(&[], &[signal(20)]).unwrap();
    assert_eq!(
        setup.file.serialized, 1,
        "the guest serializes the calls of the file before it asks for the default bind queue"
    );
    assert_eq!(setup.bind_queue(), Some(queue_id(BIND_QUEUE)));
    assert_eq!(setup.file.signalled, [(20, Some(1))]);
}

#[test]
fn a_bind_that_waited_for_a_concurrent_first_bind_uses_the_default_bind_queue_that_it_recorded() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let object = setup.create(0);
    let recorded = queue_id(BIND_QUEUE);
    setup.host.bind_queue = Some(recorded);
    setup.file.bind_queue_recorded_while_serializing = Some((SessionVm::OfFile, recorded));

    setup
        .async_va(&[map(object, 0x10_0000)], &[signal(20)])
        .unwrap();
    assert_eq!(setup.host.bind_queue_requests, 0);
    assert_eq!(setup.bind_queue(), Some(recorded));
    assert_eq!(setup.file.bind_queues, BTreeSet::from([recorded]));
    let running = Submitted::Running {
        session: CREATOR,
        fence: Fence {
            queue: recorded,
            point: NonZeroU64::new(BIND_POINT).unwrap(),
        },
    };
    assert_eq!(setup.file.signalled_with, Some(running));
    assert_eq!(setup.file.signalled, [(20, Some(1))]);
}

#[test]
fn a_default_bind_queue_that_the_host_returned_is_still_recorded_after_the_bind_fails() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let object = setup.create(0);
    setup.host.fail_next = Some(Errno::ENOMEM);
    assert_eq!(
        setup.async_va(&[map(object, 0x10_0000)], &[signal(20)]),
        Err(Errno::ENOMEM)
    );
    assert_eq!(setup.bind_queue(), Some(queue_id(BIND_QUEUE)));
    assert_eq!(setup.file.signalled, []);

    setup.async_va(&[map(object, 0x10_0000)], &[]).unwrap();
    assert_eq!(setup.host.bind_queue_requests, 1);
}

#[test]
fn a_bind_fails_before_it_is_sent_when_the_host_fails_the_request_for_the_default_bind_queue() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let object = setup.create(0);
    setup.host.bind_queue_refused = Some(Errno::ENOMEM);
    assert_eq!(
        setup.async_va(&[map(object, 0x10_0000)], &[signal(20)]),
        Err(Errno::ENOMEM)
    );
    assert!(!setup.async_va_sent());
    assert_eq!(setup.bind_queue(), None);
    assert!(setup.file.bind_queues.is_empty());
    assert_eq!(setup.file.signalled, []);
}

#[test]
fn a_bind_fails_before_it_is_sent_when_the_file_cannot_record_the_default_bind_queue() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let object = setup.create(0);
    setup.file.bind_queue_failure = Some(Errno::EIO);
    assert_eq!(
        setup.async_va(&[map(object, 0x10_0000)], &[signal(20)]),
        Err(Errno::EIO)
    );
    assert!(!setup.async_va_sent());
    assert_eq!(setup.bind_queue(), None);
    assert_eq!(setup.file.signalled, []);

    setup.file.bind_queue_failure = None;
    setup.async_va(&[map(object, 0x10_0000)], &[]).unwrap();
    assert_eq!(
        setup.host.bind_queue_requests, 2,
        "the next bind requests the bind queue again"
    );
    assert_eq!(setup.bind_queue(), Some(queue_id(BIND_QUEUE)));
}

#[test]
fn a_bind_with_a_fence_on_a_queue_other_than_the_default_bind_queue_of_the_vm_fails_with_eio() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let object = setup.create(0);
    setup.async_va(&[map(object, 0x10_0000)], &[]).unwrap();

    setup.host.bind_queue = Some(queue_id(QUEUE));
    assert_eq!(
        setup.async_va(&[unmap(0x10_0000)], &[signal(20)]),
        Err(Errno::EIO)
    );
    assert_eq!(
        setup.bind_queue(),
        Some(queue_id(BIND_QUEUE)),
        "the bind queue of the VM is still the first one"
    );
    assert_eq!(
        setup.file.bind_queues,
        BTreeSet::from([queue_id(BIND_QUEUE)])
    );
    assert_eq!(
        setup.file.signalled,
        [],
        "the guest does not signal a syncobj with a point of a queue that the VM does not bind on"
    );
}
