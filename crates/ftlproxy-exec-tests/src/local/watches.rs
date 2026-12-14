// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_executor::{CallError, Session};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{
    Compare, ObjectId, QueueId, QueueWatch, SessionEvent, SessionReply, SessionRequest, Watch,
    WatchId,
};

use super::bytes::write;
use super::{
    LocalSession, SIZE, call_for_effect, create, create_queue, create_vm, destroy_queue, exec,
    fence, session, session_with_events,
};
use crate::fake::FIRST_HANDLE;

fn run_expecting_done(session: &mut LocalSession, request: SessionRequest<&[u8]>) {
    assert_eq!(session.run(request).unwrap(), SessionReply::Done);
}

fn watch(watch: u32, object: u32, offset: u64, value: u64) -> SessionRequest<&'static [u8]> {
    SessionRequest::Watch(Watch {
        watch: WatchId(watch),
        object: ObjectId::new(object).unwrap(),
        offset,
        value,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: None,
    })
}

fn fired(watch: u32) -> SessionEvent {
    SessionEvent::WatchFired {
        watch: WatchId(watch),
        result: Ok(()),
    }
}

#[test]
fn a_watch_fires_once_its_value_holds_and_holds_up_no_request() {
    let (_, mut session, events) = session_with_events();
    let object = create(&mut session);
    run_expecting_done(&mut session, watch(7, object, 512, 5));
    write(&mut session, object, 512, &4u64.to_ne_bytes()).unwrap();
    write(&mut session, object, 512, &5u64.to_ne_bytes()).unwrap();
    assert_eq!(events.recv(), Ok(fired(7)));
}

#[test]
fn a_watch_of_the_gpu_fires_and_frees_its_id() {
    let (node, mut session, events) = session_with_events();
    let object = create(&mut session);
    run_expecting_done(&mut session, watch(7, object, 8, 1));
    assert!(matches!(
        session.run(watch(7, object, 8, 1)),
        Err(CallError::Refused(Errno::EBUSY))
    ));
    node.store(FIRST_HANDLE, 8, 1);
    assert_eq!(events.recv(), Ok(fired(7)));
    run_expecting_done(&mut session, watch(7, object, 8, 2));
}

#[test]
fn a_new_watch_under_the_id_of_a_fired_and_cancelled_one_runs_on() {
    let (node, mut session, events) = session_with_events();
    let object = create(&mut session);
    run_expecting_done(&mut session, watch(4, object, 8, 1));
    node.store(FIRST_HANDLE, 8, 1);
    assert_eq!(events.recv(), Ok(fired(4)));
    let cancel = SessionRequest::CancelWatch { watch: WatchId(4) };
    run_expecting_done(&mut session, cancel);
    run_expecting_done(&mut session, watch(4, object, 16, 2));
    assert!(matches!(
        session.run(watch(4, object, 16, 2)),
        Err(CallError::Refused(Errno::EBUSY))
    ));
    node.store(FIRST_HANDLE, 16, 2);
    assert_eq!(events.recv(), Ok(fired(4)));
}

fn queue_watch(watch: u32, queue: u32) -> SessionRequest<&'static [u8]> {
    SessionRequest::WatchQueue(QueueWatch {
        watch: WatchId(watch),
        queue: QueueId::new(queue).unwrap(),
    })
}

#[test]
fn a_watch_of_a_queue_fails_once_the_queue_is_reset_or_destroyed() {
    let (node, mut session, events) = session_with_events();
    let vm = create_vm(&mut session, 0);
    let (first, second) = (
        create_queue(&mut session, vm),
        create_queue(&mut session, vm),
    );
    let handles = node.state().queues.clone();
    run_expecting_done(&mut session, queue_watch(1, first));
    run_expecting_done(&mut session, queue_watch(2, second));
    let failed = |watch| SessionEvent::WatchFired {
        watch: WatchId(watch),
        result: Err(Errno::EIO),
    };
    node.reset(handles[0]);
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::QueueBanned(QueueId::new(first).unwrap())),
        "QueueBanned must arrive before WatchFired on a banned queue"
    );
    assert_eq!(events.recv(), Ok(failed(1)));
    destroy_queue(&mut session, second).unwrap();
    assert_eq!(events.recv(), Ok(failed(2)), "xe kills what it destroys");
    assert!(
        matches!(
            session.run(queue_watch(3, first)),
            Err(CallError::Refused(Errno::EIO))
        ),
        "a reset queue fails the start"
    );
    assert!(matches!(
        session.run(queue_watch(3, second)),
        Err(CallError::Refused(Errno::ENOENT))
    ));
    drop(session);
    assert!(events.recv().is_err(), "no other event came");
}

#[test]
fn a_watch_needs_an_aligned_u64_of_an_object() {
    let (_, mut session) = session();
    let object = create(&mut session);
    for (object, offset, errno) in [
        (object, 4, Errno::EINVAL),
        (object, u64::from(SIZE) - 4, Errno::EINVAL),
        (object, u64::MAX - 7, Errno::EINVAL),
        (object + 1, 0, Errno::ENOENT),
    ] {
        assert!(
            matches!(session.run(watch(1, object, offset, 1)), Err(CallError::Refused(refused)) if refused == errno)
        );
    }
}

#[test]
fn a_cancelled_watch_never_fires() {
    let (node, mut session, events) = session_with_events();
    let object = create(&mut session);
    run_expecting_done(&mut session, watch(3, object, 0, 9));
    let cancel = SessionRequest::CancelWatch { watch: WatchId(3) };
    run_expecting_done(&mut session, cancel);
    assert_eq!(
        session.run(cancel).unwrap(),
        SessionReply::Done,
        "a watch that does not run"
    );
    node.store(FIRST_HANDLE, 0, 9);
    drop(session);
    assert!(events.recv().is_err(), "no event came");
}

#[test]
fn a_watch_holds_its_object_after_the_close() {
    let (node, mut session, events) = session_with_events();
    let object = create(&mut session);
    run_expecting_done(&mut session, watch(1, object, 16, 2));
    let close = GemCloseArgs {
        handle: object,
        pad: 0,
    };
    call_for_effect(&mut session, DRM_IOCTL_GEM_CLOSE, &close, &[]).unwrap();
    node.store(FIRST_HANDLE, 16, 2);
    assert_eq!(events.recv(), Ok(fired(1)));
}

#[test]
fn the_end_of_a_session_ends_its_watches_and_timelines() {
    let (_, mut session, events) = session_with_events();
    let object = create(&mut session);
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    assert_eq!(
        exec(&mut session, queue, &[]).unwrap(),
        Some(fence(queue, 1))
    );
    for id in 1..=3 {
        run_expecting_done(&mut session, watch(id, object, 8 * u64::from(id), 1));
    }
    drop(session);
    assert!(
        events.recv().is_err(),
        "every thread is gone, with its events"
    );
}

#[test]
fn user_fence_watch_on_banned_queue_emits_queue_banned_before_watch_fired() {
    let (node, mut session, events) = session_with_events();
    let object = create(&mut session);
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    let host_handle = *node.state().queues.last().unwrap();
    let queue_id = QueueId::new(queue).unwrap();

    run_expecting_done(
        &mut session,
        SessionRequest::Watch(Watch {
            watch: WatchId(9),
            object: ObjectId::new(object).unwrap(),
            offset: 8,
            value: 1,
            mask: u64::MAX,
            compare: Compare::Equal,
            queue: Some(queue_id),
        }),
    );

    node.reset(host_handle);
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::QueueBanned(queue_id)),
        "QueueBanned must precede WatchFired on a banned queue"
    );
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::WatchFired {
            watch: WatchId(9),
            result: Err(Errno::EIO),
        })
    );
}

#[test]
fn watch_queue_start_on_already_banned_queue_emits_queue_banned_once() {
    let (node, mut session, events) = session_with_events();
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    let host_handle = *node.state().queues.last().unwrap();
    let queue_id = QueueId::new(queue).unwrap();

    node.reset(host_handle);
    assert!(matches!(
        session.run(queue_watch(1, queue)),
        Err(CallError::Refused(Errno::EIO))
    ));
    assert_eq!(events.recv(), Ok(SessionEvent::QueueBanned(queue_id)));

    assert!(matches!(
        session.run(queue_watch(2, queue)),
        Err(CallError::Refused(Errno::EIO))
    ));
    drop(session);
    assert!(
        events.recv().is_err(),
        "repeated start_queue on an already banned queue must not emit a duplicate QueueBanned"
    );
}
