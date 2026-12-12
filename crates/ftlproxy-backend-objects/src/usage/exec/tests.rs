// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU32;

use ftlproxy_core::walk::Binding;
use ftlproxy_wire::session::{QueueId, SessionVm, VmId};

use super::RepeatedExec;
use crate::usage::tests::{EVERY, NONE, fence, map, object, usage};

#[test]
fn an_exec_with_the_point_of_one_whose_work_did_not_complete_is_refused() {
    let mut usage = usage();
    usage.submitted(fence(1), EVERY).unwrap();
    let vm = SessionVm::Created(VmId::new(7).unwrap());
    usage.reserve(vm, 1).unwrap();
    usage.bound(vm, vec![(Some(object(3)), map(0x2000, true))]);
    assert!(matches!(
        usage.submitted(fence(1), EVERY),
        Err(RepeatedExec)
    ));
    assert_eq!(usage.completed(fence(1).queue, 1), [object(1)]);
}

#[test]
fn a_completion_brings_back_what_the_execs_up_to_its_point_could_write_then() {
    let mut usage = usage();
    let queue = fence(1).queue;
    assert_eq!(usage.used_by_exec(queue), [object(1), object(2)]);
    usage.submitted(fence(1), EVERY).unwrap();
    usage.submitted(fence(2), EVERY).unwrap();
    usage.bound(
        SessionVm::Created(VmId::new(7).unwrap()),
        vec![(
            None,
            Binding::Unmap {
                addr: 0,
                range: 0x1000,
            },
        )],
    );
    usage.submitted(fence(3), EVERY).unwrap();
    assert_eq!(usage.completed(queue, 2), [object(1), object(1)]);
    assert_eq!(usage.completed(queue, 2), [], "a point completes once");
    assert_eq!(usage.completed(queue, 3), [], "the unbind came first");
}

#[test]
fn an_exec_without_a_point_gets_a_number_that_grows_with_each_exec() {
    let mut usage = usage();
    let queue = fence(1).queue;
    assert_eq!(usage.submitted_without_point(queue, EVERY), Some(1));
    assert_eq!(usage.submitted_without_point(queue, EVERY), Some(2));
    let gone = QueueId(NonZeroU32::MAX);
    assert_eq!(usage.submitted_without_point(gone, EVERY), None);
    assert_eq!(usage.completed(queue, 1), [object(1)]);
    assert_eq!(usage.completed(queue, 1), [], "an exec completes once");
    assert_eq!(usage.submitted_without_point(queue, EVERY), Some(3));
    assert_eq!(usage.completed(queue, u64::MAX), [object(1), object(1)]);
}

#[test]
fn an_exec_records_the_synced_objects_and_needs_a_watch_until_they_came_back() {
    let mut usage = usage();
    let vm = SessionVm::Created(VmId::new(7).unwrap());
    usage.reserve(vm, 1).unwrap();
    usage.bound(vm, vec![(Some(object(3)), map(0x2000, true))]);
    let queue = fence(1).queue;
    let first = Some(|selected| selected == object(1));
    assert_eq!(
        usage.submitted_without_point(queue, Some(|_| false)),
        None,
        "nothing to bring back"
    );
    assert_eq!(usage.submitted_without_point(queue, first), Some(2));
    let message = "the work of the second exec did not come back";
    assert_eq!(
        usage.submitted_without_point(queue, NONE),
        Some(3),
        "{message}"
    );
    assert_eq!(usage.completed(queue, 3), [object(1)]);
    let message = "the work of every exec came back";
    assert_eq!(
        usage.submitted_without_point(queue, NONE),
        None,
        "{message}"
    );

    usage.submitted(fence(5), first).unwrap();
    assert_eq!(usage.completed(queue, 5), [object(1)]);
}
