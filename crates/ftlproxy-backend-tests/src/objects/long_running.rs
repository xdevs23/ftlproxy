// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use ftlproxy_backend_objects::Failure;
use ftlproxy_executor::CallError;
use ftlproxy_log::CompletionStep;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Compare, Fence, ObjectId, SessionEvent, Watch, WatchId};
use ftlproxy_xe::testing::{EXEC, EXEC_QUEUE_DESTROY};

use super::recording_session::{RecordedRequest, completion, fired, read_changed};
use super::setup::{LongRunning, long_running, run};
use super::{GEM_CLOSE, MAP, PAGE_SIZE, RAM};

#[test]
fn work_without_a_point_comes_back_once_the_value_of_its_user_fence_is_written() {
    let LongRunning {
        mut setup,
        fence,
        buffer,
        queue,
        ..
    } = long_running();
    setup.submit(queue, 1, Some((0x1_0040, 7)));
    let watch = completion(1, fence, 0x40, 7, queue);
    assert_eq!(setup.seen(), [RecordedRequest::Call(EXEC), watch]);

    let fired = [fired(1, Ok(()))];
    assert_eq!(setup.report(&fired), [], "the watch is not for the guest");
    let read = [RecordedRequest::ReadChanged(vec![fence, buffer])];
    assert_eq!(
        setup.seen(),
        read,
        "nothing changed, so the guest is not held"
    );
    assert_eq!(setup.report(&fired), []);
    assert_eq!(setup.seen(), [], "a watch fires once");
}

#[test]
fn each_exec_completes_with_its_watch_and_one_without_a_watch_with_the_next() {
    let LongRunning {
        mut setup,
        vm,
        fence,
        buffer,
        queue,
    } = long_running();
    setup.submit(queue, 1, Some((0x1_0000, 1)));
    let later = setup.create(&[run(RAM + 0x2000, 1)]);
    setup.bind(vm, MAP, later, 0x3_0000, PAGE_SIZE);
    setup.forget_seen();
    setup.submit(queue, 1, None);
    setup.submit(queue, 1, Some((0x1_0000, 2)));
    let seen = [
        RecordedRequest::Call(EXEC),
        RecordedRequest::Call(EXEC),
        completion(2, fence, 0, 2, queue),
    ];
    assert_eq!(setup.seen(), seen, "no watch is cancelled");

    assert_eq!(setup.report(&[fired(1, Ok(()))]), []);
    let read = BTreeSet::from([fence, buffer]);
    assert_eq!(read_changed(setup.seen()), read, "{later} was bound after");
    assert_eq!(setup.report(&[fired(2, Ok(()))]), []);
    let read = BTreeSet::from([fence, buffer, later]);
    assert_eq!(read_changed(setup.seen()), read);
}

#[test]
fn a_later_value_completes_the_earlier_execs_and_ends_their_watches() {
    let LongRunning {
        mut setup,
        fence,
        buffer,
        queue,
        ..
    } = long_running();
    setup.submit(queue, 1, Some((0x1_0000, 1)));
    setup.submit(queue, 1, Some((0x1_0000, 2)));
    setup.forget_seen();

    assert_eq!(setup.report(&[fired(2, Ok(()))]), []);
    let mut seen = setup.seen();
    let message = "the second value overtook the first";
    assert_eq!(
        seen.remove(0),
        RecordedRequest::Cancel(WatchId(1)),
        "{message}"
    );
    assert_eq!(read_changed(seen), BTreeSet::from([fence, buffer]));
    assert_eq!(setup.report(&[fired(1, Ok(()))]), []);
    assert_eq!(setup.seen(), [], "the first watch ended");
}

#[test]
fn a_watch_that_a_reset_ends_brings_back_the_work_and_any_other_error_loses_it() {
    let LongRunning {
        mut setup,
        fence,
        buffer,
        queue,
        ..
    } = long_running();
    setup.submit(queue, 1, Some((0x1_0000, 1)));
    setup.submit(queue, 1, Some((0x1_0000, 2)));
    setup.forget_seen();

    assert_eq!(setup.report(&[fired(1, Err(Errno::EIO))]), []);
    let read = BTreeSet::from([fence, buffer]);
    assert_eq!(read_changed(setup.seen()), read, "the reset ended the work");
    let memory = setup.memory.clone();
    let events = vec![fired(2, Err(Errno::EFAULT))];
    let failed = setup.objects.reported(&mut setup.executor, &memory, events);
    assert!(matches!(
        failed,
        Err(Failure::Completion {
            step: CompletionStep::Watch,
            error: Some(CallError::Refused(Errno::EFAULT)),
        })
    ));
}

#[test]
fn an_exec_that_runs_nothing_changes_nothing_in_a_long_running_vm() {
    let LongRunning {
        mut setup, queue, ..
    } = long_running();
    setup.submit(queue, 0, Some((0x1_0000, 1)));
    assert_eq!(setup.seen(), [RecordedRequest::Call(EXEC)]);
    setup.destroy(queue);
    assert_eq!(setup.seen(), [RecordedRequest::Call(EXEC_QUEUE_DESTROY)]);
}

#[test]
fn the_work_of_an_exec_whose_user_fence_is_in_no_object_ends_with_its_queue() {
    let LongRunning {
        mut setup,
        fence,
        buffer,
        queue,
        ..
    } = long_running();
    setup.submit(queue, 1, Some((0x3_0000, 1)));
    assert_eq!(
        setup.seen(),
        [RecordedRequest::Call(EXEC)],
        "nothing is mapped there"
    );
    setup.destroy(queue);
    let mut destroyed = setup.seen();
    let read = read_changed(destroyed.split_off(1));
    assert_eq!(destroyed, [RecordedRequest::Call(EXEC_QUEUE_DESTROY)]);
    assert_eq!(read, BTreeSet::from([fence, buffer]));
}

#[test]
fn closing_the_object_of_a_user_fence_hands_the_work_to_a_later_watch() {
    let LongRunning {
        mut setup,
        vm,
        fence,
        buffer,
        queue,
    } = long_running();
    setup.submit(queue, 1, Some((0x1_0000, 1)));
    setup.close(fence);
    let watch = completion(1, fence, 0, 1, queue);
    let cancel = RecordedRequest::Cancel(WatchId(1));
    let closed = [
        RecordedRequest::Call(EXEC),
        watch,
        RecordedRequest::Call(GEM_CLOSE),
        cancel,
    ];
    assert_eq!(setup.seen(), closed);

    let second = setup.create(&[run(RAM + 0x2000, 1)]);
    setup.bind(vm, MAP, second, 0x3_0000, PAGE_SIZE);
    setup.bind(vm, DRM_XE_VM_BIND_OP_UNMAP, 0, 0x2_0000, PAGE_SIZE);
    setup.forget_seen();
    setup.submit(queue, 1, Some((0x3_0000, 2)));
    let watch = completion(2, second, 0, 2, queue);
    assert_eq!(setup.seen(), [RecordedRequest::Call(EXEC), watch]);
    assert_eq!(setup.report(&[fired(2, Ok(()))]), []);
    let read = BTreeSet::from([buffer, second]);
    assert_eq!(
        read_changed(setup.seen()),
        read,
        "{buffer} from the first exec"
    );
}

#[test]
fn destroying_the_queue_ends_its_watches_and_brings_back_the_work() {
    let LongRunning {
        mut setup,
        fence,
        buffer,
        queue,
        ..
    } = long_running();
    setup.submit(queue, 1, Some((0x1_0000, 1)));
    setup.forget_seen();
    setup.destroy(queue);
    let mut destroyed = setup.seen();
    let read = read_changed(destroyed.split_off(2));
    let ended = [
        RecordedRequest::Call(EXEC_QUEUE_DESTROY),
        RecordedRequest::Cancel(WatchId(1)),
    ];
    assert_eq!(destroyed, ended);
    assert_eq!(read, BTreeSet::from([fence, buffer]));
}

#[test]
fn a_point_and_a_user_fence_complete_in_one_read_back() {
    let LongRunning {
        mut setup,
        fence,
        buffer,
        queue: long_running,
        ..
    } = long_running();
    let vm = setup.vm();
    let target = setup.create(&[run(RAM + 0x2000, 1)]);
    setup.bind(vm, MAP, target, 0, PAGE_SIZE);
    let queue = setup.queue(vm);
    setup.exec(queue);
    setup.submit(long_running, 1, Some((0x1_0000, 1)));
    setup.forget_seen();

    let point = Fence {
        queue,
        point: NonZeroU64::MIN,
    };
    let signalled = SessionEvent::FenceSignalled(point);
    assert_eq!(setup.report(&[signalled, fired(1, Ok(()))]), [signalled]);
    let read = BTreeSet::from([fence, buffer, target]);
    assert_eq!(read_changed(setup.seen()), read);
}

#[test]
fn the_object_of_a_watch_comes_back_for_the_guest_and_for_a_completion() {
    let LongRunning {
        mut setup,
        fence,
        buffer,
        queue,
        ..
    } = long_running();
    setup.submit(queue, 1, Some((0x1_0000, 1)));
    setup.submit(queue, 1, Some((0x1_0000, 2)));
    let memory = setup.memory.clone();
    for id in [1, 2] {
        let watch = Watch {
            watch: WatchId(id),
            object: ObjectId::new(fence).unwrap(),
            offset: 0,
            value: u64::from(id),
            mask: u64::MAX,
            compare: Compare::Equal,
            queue: None,
        };
        setup
            .objects
            .watch(&mut setup.executor, &memory, watch)
            .unwrap();
    }
    setup.forget_seen();
    let read = [RecordedRequest::ReadChanged(vec![fence, buffer])];

    assert_eq!(setup.report(&[fired(3, Ok(()))]), [fired(1, Ok(()))]);
    assert_eq!(setup.seen(), read, "the watch of the guest alone");
    assert_eq!(setup.report(&[fired(1, Ok(()))]), []);
    assert_eq!(setup.seen(), read, "the completion alone");
    let together = [fired(4, Ok(())), fired(2, Ok(()))];
    assert_eq!(setup.report(&together), [fired(2, Ok(()))]);
    assert_eq!(setup.seen(), read, "both in one read-back");
}
