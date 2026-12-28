// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::walk::Completion;
use ftlproxy_file_vm_stand_in::uapi::{
    AsyncVa, IOCTL_ASYNC_VA, IOCTL_SUBMIT, Submit, SyncPoint, VA_OP_MAP, VA_OP_UNMAP, VaOp,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Fence, SessionEvent, SessionVm, VmId};
use zerocopy::IntoBytes;

use super::{
    GUEST_MEMORY_AT, HOST_OBJECT_AT, StandInSession, StandInSetup, call, create_host_object,
    create_queue, page, session, submit, watched_session,
};
use crate::local::{default_bind_queue, fence, list};

fn map_host_object(object: u32) -> VaOp {
    VaOp {
        handle: object,
        op: VA_OP_MAP,
        offset: 0,
        addr: HOST_OBJECT_AT,
        range: page(),
    }
}

fn async_va(
    session: &mut StandInSession,
    ops: &[VaOp],
    waits: &[SyncPoint],
) -> Result<Option<Fence>, Errno> {
    let va = AsyncVa {
        num_ops: u32::try_from(ops.len()).unwrap(),
        num_waits: u32::try_from(waits.len()).unwrap(),
        ..AsyncVa::default()
    };
    let arrays = [ops.as_bytes(), waits.as_bytes()];
    let sent: Vec<&[u8]> = arrays
        .into_iter()
        .filter(|array| !array.is_empty())
        .collect();
    let (returned, fence) = call(session, IOCTL_ASYNC_VA, &va, &list(&sent))?;
    assert_eq!(
        returned, va,
        "the guest gets back the counts and addresses that it sent"
    );
    Ok(fence)
}

#[test]
fn asynchronous_binds_into_the_vm_of_the_file_signal_points_of_its_default_bind_queue() {
    let (StandInSetup { node, mut session }, events) = watched_session(Some(Completion::Syncobj));
    let queue = create_queue(&mut session).unwrap();
    let object = create_host_object(&mut session);
    assert_eq!(submit(&mut session, queue), Some(fence(queue, 1)));
    let queue_timeline = node.fake().state().submitted[0].0;
    let bind_queue = default_bind_queue(&mut session, SessionVm::OfFile).unwrap();
    assert_ne!(bind_queue, queue, "the bind queue is a separate queue");

    let after_the_submit = SyncPoint {
        handle: queue,
        pad: 0,
        point: 1,
    };
    let map = map_host_object(object);
    assert_eq!(
        async_va(&mut session, &[map], &[after_the_submit]),
        Ok(Some(fence(bind_queue, 1)))
    );
    let unmap = VaOp {
        op: VA_OP_UNMAP,
        addr: HOST_OBJECT_AT,
        range: page(),
        ..VaOp::default()
    };
    assert_eq!(
        async_va(&mut session, &[unmap], &[]),
        Ok(Some(fence(bind_queue, 2))),
        "the next bind signals the next point of the bind queue"
    );

    {
        let state = node.fake().state();
        assert_eq!(
            state.waited,
            [(queue_timeline, 1)],
            "the first bind waits for the timeline of the queue"
        );
        let [_, (bind_timeline, 1), (next_timeline, 2)] = state.submitted[..] else {
            panic!(
                "{:?} are not the signals of the submission and the two binds",
                state.submitted
            );
        };
        assert_eq!(next_timeline, bind_timeline);
        assert_ne!(bind_timeline, queue_timeline);
    }
    let ran: Vec<_> = node.ops().iter().map(|op| (op.op, op.addr)).collect();
    assert_eq!(
        ran,
        [(VA_OP_MAP, HOST_OBJECT_AT), (VA_OP_UNMAP, HOST_OBJECT_AT)]
    );

    node.fake().complete();
    let queue_of = |event: &SessionEvent| match event {
        SessionEvent::FenceSignalled(fence) => fence.queue.get(),
        other => panic!("unexpected event {other:?}"),
    };
    let mut seen = [events.recv().unwrap(), events.recv().unwrap()];
    let mut expected = [
        SessionEvent::FenceSignalled(fence(queue, 1)),
        SessionEvent::FenceSignalled(fence(bind_queue, 2)),
    ];
    seen.sort_by_key(queue_of);
    expected.sort_by_key(queue_of);
    assert_eq!(seen, expected);
}

#[test]
fn every_request_for_the_default_bind_queue_of_a_vm_returns_the_same_queue() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let bind_queue = default_bind_queue(&mut session, SessionVm::OfFile).unwrap();
    assert_eq!(
        default_bind_queue(&mut session, SessionVm::OfFile),
        Ok(bind_queue)
    );
    assert_eq!(
        node.commands(),
        Vec::<u32>::new(),
        "the executor does not send a command to the node for the queue"
    );
    let on_the_bind_queue = Submit {
        queue: bind_queue,
        address: GUEST_MEMORY_AT,
        ..Submit::default()
    };
    assert_eq!(
        call(&mut session, IOCTL_SUBMIT, &on_the_bind_queue, &[]).map(|_| ()),
        Err(Errno::ENOENT),
        "the caller cannot submit on the bind queue"
    );
}

#[test]
fn an_asynchronous_bind_on_the_default_bind_queue_fails_before_the_queue_exists() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let object = create_host_object(&mut session);
    assert_eq!(
        async_va(&mut session, &[map_host_object(object)], &[]),
        Err(Errno::EINVAL)
    );
    assert!(node.ops().is_empty(), "the bind did not run");
}

#[test]
fn only_a_vm_of_the_session_where_work_signals_syncobjs_has_a_default_bind_queue() {
    let mut user_fences = session(Some(Completion::UserFence)).session;
    assert_eq!(
        default_bind_queue(&mut user_fences, SessionVm::OfFile),
        Err(Errno::EINVAL)
    );
    let mut without_a_vm = session(None).session;
    assert_eq!(
        default_bind_queue(&mut without_a_vm, SessionVm::OfFile),
        Err(Errno::ENOENT)
    );
    let mut syncobjs = session(Some(Completion::Syncobj)).session;
    let created = SessionVm::Created(VmId::new(1).unwrap());
    assert_eq!(
        default_bind_queue(&mut syncobjs, created),
        Err(Errno::ENOENT)
    );
}

#[test]
fn a_failed_asynchronous_bind_does_not_use_up_a_point_of_the_default_bind_queue() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let object = create_host_object(&mut session);
    let map = map_host_object(object);
    let bind_queue = default_bind_queue(&mut session, SessionVm::OfFile).unwrap();
    node.set_fail_next(Errno::ENOSPC);
    assert_eq!(async_va(&mut session, &[map], &[]), Err(Errno::ENOSPC));

    assert_eq!(
        async_va(&mut session, &[map], &[]),
        Ok(Some(fence(bind_queue, 1))),
        "the failed bind did not use up point 1"
    );
    assert_eq!(node.ops().len(), 1, "only the second bind ran");
}
