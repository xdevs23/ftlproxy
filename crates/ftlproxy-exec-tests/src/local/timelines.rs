// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::walk::{Signal, WaitSyncs};
use ftlproxy_executor::{CallError, CallOutcome, Session};
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Fence, QueueId, SessionEvent};
use ftlproxy_xe::nr::{EXEC, VM_BIND};
use ftlproxy_xe::sync::Sync;
use zerocopy::IntoBytes;

use super::bytes::read;
use super::{
    bind, call_for_effect, create, create_queue, create_vm, created_vm, default_bind_queue,
    destroy_queue, exec, fence, list, session, session_with_events,
};

fn wait_for(queue: u32, point: u64) -> DrmXeSync {
    Sync::wait_on_queue(queue, point)
}

#[test]
fn each_exec_signals_the_next_point_of_its_queue() {
    let (node, mut session, events) = session_with_events();
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    let fences: Vec<Option<Fence>> = (0..3)
        .map(|_| exec(&mut session, queue, &[]).unwrap())
        .collect();
    let point = |point| Some(fence(queue, point));
    assert_eq!(fences, [point(1), point(2), point(3)]);
    let syncobj = node.state().submitted[0].0;
    assert_eq!(
        node.state().submitted,
        [(syncobj, 1), (syncobj, 2), (syncobj, 3)]
    );
    node.complete();
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::FenceSignalled(fence(queue, 3)))
    );
    assert_eq!(exec(&mut session, queue, &[]).unwrap(), point(4));
    node.complete();
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::FenceSignalled(fence(queue, 4)))
    );
}

#[test]
fn the_points_of_each_queue_come_in_order() {
    let (node, mut session, events) = session_with_events();
    let vm = create_vm(&mut session, 0);
    let queues = [
        create_queue(&mut session, vm),
        create_queue(&mut session, vm),
    ];
    let mut last = [0, 0];
    for round in 1..=3 {
        for queue in queues {
            let signals = exec(&mut session, queue, &[]).unwrap();
            assert_eq!(signals, Some(fence(queue, round)));
        }
        node.complete();
        while last != [round, round] {
            let Ok(SessionEvent::FenceSignalled(fence)) = events.recv() else {
                panic!("the events end");
            };
            let index = queues
                .iter()
                .position(|queue| *queue == fence.queue.0.get())
                .unwrap();
            assert!(
                fence.point.get() > last[index],
                "{fence:?} after point {}",
                last[index]
            );
            last[index] = fence.point.get();
        }
    }
}

#[test]
fn queues_cross_by_ids_that_name_no_later_queue() {
    let (node, mut session) = session();
    let vm = create_vm(&mut session, 0);
    let first = create_queue(&mut session, vm);
    assert_eq!(first, 1, "the executor assigns id 1 to the first queue");
    assert_eq!(
        exec(&mut session, first, &[]).unwrap(),
        Some(fence(first, 1))
    );
    destroy_queue(&mut session, first).unwrap();
    assert_eq!(node.state().queues, Vec::<u32>::new());
    assert_eq!(destroy_queue(&mut session, first), Err(Errno::ENOENT));
    assert!(matches!(
        exec(&mut session, first, &[]),
        Err(CallError::Refused(Errno::ENOENT))
    ));
    let second = create_queue(&mut session, vm);
    assert_eq!(
        exec(&mut session, second, &[]).unwrap(),
        Some(fence(second, 1)),
        "a new queue has a new timeline"
    );
    drop(session);
    assert_eq!(
        node.state().syncobjs.len(),
        1,
        "the timeline of the first queue is gone"
    );
}

#[test]
fn an_exec_that_the_kernel_fails_takes_no_point() {
    let (node, mut session) = session();
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    assert_eq!(
        exec(&mut session, queue, &[]).unwrap(),
        Some(fence(queue, 1))
    );
    let again = Errno::new(ftlproxy_uapi::linux::EAGAIN).unwrap();
    for errno in [again, Errno::ECANCELED] {
        node.state().exec_fails = Some(errno);
        assert!(
            matches!(exec(&mut session, queue, &[]), Err(CallError::Refused(refused)) if refused == errno)
        );
    }
    assert_eq!(node.state().eventfds, 1, "only the exec that ran waits");
    node.state().exec_fails = None;
    let fence = exec(&mut session, queue, &[]).unwrap();
    assert_eq!(fence, Some(self::fence(queue, 2)));
}

#[test]
fn a_session_whose_fences_cannot_be_read_is_lost() {
    let (node, mut session, events) = session_with_events();
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    assert_eq!(
        exec(&mut session, queue, &[]).unwrap(),
        Some(fence(queue, 1))
    );
    node.state().query_fails = Some(Errno::EINVAL);
    node.complete();
    assert_eq!(events.recv(), Ok(SessionEvent::Lost(Errno::EINVAL)));
    assert!(matches!(
        exec(&mut session, queue, &[]),
        Err(CallError::Lost)
    ));
    assert_eq!(
        read(&mut session, 1, 0, 1),
        Err(Errno::ECANCELED),
        "every request fails"
    );
}

#[test]
fn work_on_a_long_running_vm_signals_no_timeline() {
    let (node, mut session) = session();
    let vm = create_vm(&mut session, DRM_XE_VM_CREATE_FLAG_LR_MODE);
    let queue = create_queue(&mut session, vm);
    assert_eq!(exec(&mut session, queue, &[]).unwrap(), None);
    assert_eq!(node.state().submitted, []);
}

#[test]
fn a_wait_names_a_point_of_a_queue_and_nothing_else() {
    let (node, mut session) = session();
    let vm = create_vm(&mut session, 0);
    let (queue, other) = (
        create_queue(&mut session, vm),
        create_queue(&mut session, vm),
    );
    assert_eq!(
        exec(&mut session, queue, &[]).unwrap(),
        Some(fence(queue, 1))
    );
    let waiting = exec(&mut session, other, &[wait_for(queue, 1)]).unwrap();
    assert_eq!(waiting, Some(fence(other, 1)));
    let syncobj = node.state().submitted[0].0;
    assert_eq!(node.state().waited, [(syncobj, 1)]);
    let mut binary = wait_for(queue, 1);
    binary.type_ = DRM_XE_SYNC_TYPE_SYNCOBJ;
    let mut signal = wait_for(queue, 9);
    signal.flags = DRM_XE_SYNC_FLAG_SIGNAL;
    for refused in [wait_for(other + 1, 1), binary, signal] {
        assert!(
            matches!(
                exec(&mut session, other, &[refused]),
                Err(CallError::Refused(Errno::EINVAL))
            ),
            "{refused:?}"
        );
    }
}

#[test]
fn a_bind_completes_before_its_reply_and_takes_no_user_fence() {
    let (node, mut session) = session();
    let object = create(&mut session);
    let vm = create_vm(&mut session, DRM_XE_VM_CREATE_FLAG_LR_MODE);
    call_for_effect(&mut session, DRM_IOCTL_XE_VM_BIND, &bind(vm, object), &[]).unwrap();
    assert_eq!(node.state().bind_fences, 1);
    let mut fenced = bind(vm, object);
    fenced.num_syncs = 1;
    let fence = Sync::signal_entry(Signal::UserFence {
        addr: 0x1000,
        value: 1,
    });
    let refused = call_for_effect(
        &mut session,
        DRM_IOCTL_XE_VM_BIND,
        &fenced,
        &list(&[fence.as_bytes()]),
    );
    assert_eq!(refused.err(), Some(Errno::EINVAL));
}

#[test]
fn a_bind_waits_again_after_an_interrupt_and_on_without_its_reset_queue() {
    let (node, mut session) = session();
    let object = create(&mut session);
    let vm = create_vm(&mut session, DRM_XE_VM_CREATE_FLAG_LR_MODE);
    let queue = create_queue(&mut session, vm);
    let handle = *node.state().queues.last().unwrap();
    let on_queue = DrmXeVmBind {
        exec_queue_id: queue,
        ..bind(vm, object)
    };
    node.state().wait_fails = vec![Errno::EINTR];
    call_for_effect(&mut session, DRM_IOCTL_XE_VM_BIND, &on_queue, &[]).unwrap();
    assert_eq!(node.state().waits, [handle, handle]);
    node.state().waits.clear();
    node.state().wait_fails = vec![Errno::EIO];
    let reset = call_for_effect(&mut session, DRM_IOCTL_XE_VM_BIND, &on_queue, &[]);
    assert_eq!(reset.err(), Some(Errno::EIO));
    assert_eq!(
        node.state().waits,
        [handle, 0],
        "the fence is free once written"
    );
}

#[test]
fn a_bind_on_the_default_bind_queue_signals_a_point_of_that_queue_and_returns_a_ready_fence() {
    let (node, mut session, events) = session_with_events();
    let object = create(&mut session);
    let vm = create_vm(&mut session, 0);
    let user_queue = create_queue(&mut session, vm);
    let exec_fence = exec(&mut session, user_queue, &[]).unwrap().unwrap();
    let user_syncobj = node.state().submitted[0].0;
    let bind_queue = default_bind_queue(&mut session, created_vm(vm)).unwrap();
    assert_ne!(bind_queue, user_queue, "the bind queue is a separate queue");

    let mut default_bind = bind(vm, object);
    default_bind.num_syncs = 1;
    let wait_exec = wait_for(user_queue, exec_fence.point.get());
    let CallOutcome::Ready(bound_default) = session
        .call_deferred(
            VM_BIND,
            default_bind.as_bytes(),
            &list(&[wait_exec.as_bytes()]),
        )
        .unwrap()
    else {
        panic!("Syncobj VM_BIND must return CallOutcome::Ready without DeferredBind");
    };
    assert_eq!(bound_default.called.result, Ok(Vec::new()));
    assert_eq!(bound_default.fence, Some(fence(bind_queue, 1)));
    assert_eq!(node.state().bind_fences, 0);
    assert_eq!(node.state().waited, [(user_syncobj, 1)]);

    assert!(matches!(
        exec(&mut session, bind_queue, &[]),
        Err(CallError::Refused(Errno::ENOENT))
    ));
    assert_eq!(destroy_queue(&mut session, bind_queue), Err(Errno::ENOENT));

    let explicit_bind = DrmXeVmBind {
        exec_queue_id: user_queue,
        ..bind(vm, object)
    };
    let CallOutcome::Ready(bound_explicit) = session
        .call_deferred(VM_BIND, explicit_bind.as_bytes(), &[])
        .unwrap()
    else {
        panic!("explicit-queue Syncobj VM_BIND must return CallOutcome::Ready");
    };
    assert_eq!(bound_explicit.called.result, Ok(Vec::new()));
    assert_eq!(bound_explicit.fence, Some(fence(user_queue, 2)));

    node.complete();
    let queue_of = |event: &SessionEvent| match event {
        SessionEvent::FenceSignalled(f) => f.queue.get(),
        other => panic!("unexpected event {other:?}"),
    };
    let mut seen = [events.recv().unwrap(), events.recv().unwrap()];
    let mut expected = [
        SessionEvent::FenceSignalled(fence(bind_queue, 1)),
        SessionEvent::FenceSignalled(fence(user_queue, 2)),
    ];
    seen.sort_by_key(queue_of);
    expected.sort_by_key(queue_of);
    assert_eq!(seen, expected);
}

#[test]
fn binds_on_the_default_bind_queue_of_a_vm_signal_successive_points_of_that_queue() {
    let (node, mut session) = session();
    let object = create(&mut session);
    let vm = create_vm(&mut session, 0);
    let bind_queue = default_bind_queue(&mut session, created_vm(vm)).unwrap();
    let mut bind_on_default = || {
        let CallOutcome::Ready(bound) = session
            .call_deferred(VM_BIND, bind(vm, object).as_bytes(), &[])
            .unwrap()
        else {
            panic!(
                "a VM_BIND into a VM where submitted work signals syncobjs must return CallOutcome::Ready"
            );
        };
        bound.fence
    };
    assert_eq!(bind_on_default(), Some(fence(bind_queue, 1)));
    assert_eq!(bind_on_default(), Some(fence(bind_queue, 2)));
    let state = node.state();
    let [first, second] = state.bound[..] else {
        panic!("{:?} are not the two binds", state.bound);
    };
    assert_eq!(first, second);
    assert!(
        state.objects.contains_key(&first),
        "the binds map the object"
    );
}

#[test]
fn a_closed_session_hands_out_no_more_events() {
    let (node, mut session, events) = session_with_events();
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    assert_eq!(
        exec(&mut session, queue, &[]).unwrap(),
        Some(fence(queue, 1))
    );
    drop(session);
    node.complete();
    assert!(events.recv().is_err(), "the thread and its events are gone");
}

#[test]
fn timeline_completion_on_banned_queue_emits_queue_banned_once_before_fence_signalled() {
    let (node, mut session, events) = session_with_events();
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    let host_handle = *node.state().queues.last().unwrap();

    assert_eq!(
        exec(&mut session, queue, &[]).unwrap(),
        Some(fence(queue, 1))
    );
    node.complete();
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::FenceSignalled(fence(queue, 1)))
    );

    assert_eq!(
        exec(&mut session, queue, &[]).unwrap(),
        Some(fence(queue, 2))
    );
    node.reset(host_handle);
    node.complete();
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::QueueBanned(QueueId::new(queue).unwrap())),
        "QueueBanned must precede FenceSignalled"
    );
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::FenceSignalled(fence(queue, 2)))
    );

    assert_eq!(
        exec(&mut session, queue, &[]).unwrap(),
        Some(fence(queue, 3))
    );
    node.complete();
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::FenceSignalled(fence(queue, 3))),
        "subsequent completion on an already banned queue must not emit a duplicate QueueBanned"
    );
}

#[test]
fn failed_exec_on_banned_queue_emits_queue_banned_once() {
    let (node, mut session, events) = session_with_events();
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    let queue_id = QueueId::new(queue).unwrap();
    let host_handle = *node.state().queues.last().unwrap();
    let exec_args = DrmXeExec {
        exec_queue_id: queue,
        address: 0x10_0000,
        num_batch_buffer: 1,
        ..Default::default()
    };

    node.reset(host_handle);
    node.state().exec_fails = Some(Errno::ECANCELED);
    let first = session.call(EXEC, exec_args.as_bytes(), &[]).unwrap();
    assert_eq!(first.called.result, Err(Errno::ECANCELED));
    assert_eq!(first.fence, None);
    assert_eq!(first.banned_queue, Some(queue_id));
    assert_eq!(events.recv(), Ok(SessionEvent::QueueBanned(queue_id)));

    let second = session.call(EXEC, exec_args.as_bytes(), &[]).unwrap();
    assert_eq!(second.called.result, Err(Errno::ECANCELED));
    assert_eq!(second.fence, None);
    assert_eq!(second.banned_queue, Some(queue_id));
    drop(session);
    assert!(
        events.recv().is_err(),
        "repeated failed exec on a banned queue must not emit a duplicate QueueBanned"
    );
}
