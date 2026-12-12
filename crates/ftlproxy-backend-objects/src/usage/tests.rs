// SPDX-License-Identifier: GPL-3.0-only

use std::num::{NonZeroU32, NonZeroU64};

use ftlproxy_core::walk::{Backing, Binding, Completion, DriverQueueState, Queue as WalkQueue};
use ftlproxy_log::RecordedId;
use ftlproxy_vm::ObjectOffset;
use ftlproxy_wire::session::{Fence, ObjectId, QueueId, SessionVm, VmId};

use super::Usage;

pub(super) fn object(id: u32) -> ObjectId {
    ObjectId::new(id).unwrap()
}

pub(super) fn fence(point: u64) -> Fence {
    Fence {
        queue: QueueId(NonZeroU32::MIN),
        point: NonZeroU64::new(point).unwrap(),
    }
}

pub(super) const EVERY: Option<fn(ObjectId) -> bool> = Some(|_| true);

pub(super) const NONE: Option<fn(ObjectId) -> bool> = None;

pub(super) fn map(addr: u64, writable: bool) -> Binding {
    Binding::Map {
        addr,
        range: 0x1000,
        backing: Backing::Object { offset: 0 },
        writable,
    }
}

pub(super) fn usage() -> Usage {
    let vm = VmId::new(7).unwrap();
    let mut usage = Usage::new(None);
    usage.add_vm(vm, Completion::Syncobj).unwrap();
    let vm = SessionVm::Created(vm);
    usage.reserve(vm, 2).unwrap();
    let binds = vec![
        (Some(object(1)), map(0, true)),
        (Some(object(2)), map(0x1000, false)),
    ];
    usage.bound(vm, binds);
    usage
        .add_queue(fence(1).queue, vm, DriverQueueState::new(1))
        .unwrap();
    usage
}

#[test]
fn a_vm_or_queue_whose_id_the_records_have_is_refused_and_keeps_its_record() {
    let mut usage = usage();
    let vm = VmId::new(7).unwrap();
    let queue = fence(1).queue;
    assert_eq!(
        usage.add_vm(vm, Completion::UserFence),
        Err(RecordedId::Vm(7))
    );
    let state = DriverQueueState::new(2);
    assert_eq!(
        usage.add_queue(queue, SessionVm::Created(vm), state),
        Err(RecordedId::Queue(queue.get()))
    );
    let recorded = WalkQueue {
        state: DriverQueueState::new(1),
        completion: Completion::Syncobj,
    };
    assert_eq!(usage.queue(queue), Some(recorded));
}

#[test]
fn a_queue_has_the_state_that_the_driver_kept_and_the_completion_of_its_vm() {
    let usage = usage();
    let queue = WalkQueue {
        state: DriverQueueState::new(1),
        completion: Completion::Syncobj,
    };
    assert_eq!(usage.queue(fence(1).queue), Some(queue));
    assert_eq!(usage.queue(QueueId(NonZeroU32::MAX)), None);
    let place = ObjectOffset {
        object: object(2),
        offset: 8,
    };
    assert_eq!(usage.object_at(fence(1).queue, 0x1008, 8), Some(place));
}

#[test]
fn a_destroyed_queue_returns_its_unreported_work_and_forgets_it() {
    let mut usage = usage();
    usage.submitted(fence(1), EVERY).unwrap();
    let queue = fence(1).queue;
    assert_eq!(usage.remove_queue(queue), [object(1)]);
    assert_eq!(usage.completed(queue, 1), []);
    usage.submitted(fence(2), EVERY).unwrap();
    assert_eq!(usage.completed(queue, 2), [], "the queue is gone");
}

#[test]
fn a_session_of_a_driver_with_a_vm_of_the_file_has_that_vm_from_the_start() {
    let mut usage = Usage::new(Some(Completion::UserFence));
    let vm = SessionVm::OfFile;
    assert!(usage.has_vm(vm));
    usage.reserve(vm, 1).unwrap();
    usage.bound(vm, vec![(Some(object(4)), map(0x3000, true))]);
    let queue = fence(1).queue;
    usage
        .add_queue(queue, vm, DriverQueueState::new(5))
        .unwrap();
    let recorded = WalkQueue {
        state: DriverQueueState::new(5),
        completion: Completion::UserFence,
    };
    assert_eq!(usage.queue(queue), Some(recorded));
    assert_eq!(usage.every_mapping_of(object(4)), [(vm, 0x3000..0x4000)]);
}

#[test]
fn a_session_of_a_driver_without_a_vm_of_the_file_has_none() {
    let usage = Usage::new(None);
    assert!(!usage.has_vm(SessionVm::OfFile));
}
