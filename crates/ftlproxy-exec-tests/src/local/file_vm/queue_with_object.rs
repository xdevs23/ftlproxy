// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::walk::Completion;
use ftlproxy_file_vm_stand_in::uapi::{
    IOCTL_QUEUE_WITH_OBJECT_CREATE, QueueWithObjectCreate, VA_OP_MAP,
};

use super::{HOST_OBJECT_AT, StandInSetup, call, map_object, session, submit};

#[test]
fn a_call_that_creates_a_queue_and_an_object_returns_ids_of_the_executor_for_both() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let create = QueueWithObjectCreate::default();
    let (created, fence) =
        call(&mut session, IOCTL_QUEUE_WITH_OBJECT_CREATE, &create, &[]).unwrap();
    assert_eq!(fence, None);
    assert_eq!(
        (created.queue, created.object),
        (1, 1),
        "the ids of the executor"
    );

    assert!(
        submit(&mut session, created.queue).is_some(),
        "the queue runs work"
    );
    map_object(&mut session, created.object).unwrap();
    let state = node.fake().state();
    let [host_queue] = state.queues[..] else {
        panic!("{:?} are not the one queue", state.queues);
    };
    let [map] = node.ops()[..] else {
        panic!("{:?} are not the one map", node.ops());
    };
    assert_eq!((map.op, map.addr), (VA_OP_MAP, HOST_OBJECT_AT));
    assert!(state.objects.contains_key(&map.handle));
    assert_ne!(map.handle, host_queue);
}
