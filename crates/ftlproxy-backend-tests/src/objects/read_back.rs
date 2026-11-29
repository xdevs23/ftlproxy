// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::os::unix::fs::FileExt;

use ftlproxy_backend_objects::Failure;
use ftlproxy_executor::CallError;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{QueueWatch, SessionEvent, WatchId};
use ftlproxy_xe::testing::EXEC;
use vm_memory::{Bytes, GuestAddress};

use super::recording_session::{RecordedRequest, point, read_changed};
use super::setup::{Setup, run};
use super::{MAP, PAGE_SIZE, RAM};

#[test]
fn the_work_of_a_queue_comes_back_where_the_guest_left_the_bytes_alone() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM + 0x2000, 1), run(RAM, 1)]);
    let other = setup.create(&[run(RAM + 0x1000, 1)]);
    let vm = setup.vm();
    setup.bind(vm, MAP, object, 0, 2 * PAGE_SIZE);
    let queue = setup.queue(vm);
    setup.exec(queue);
    setup.memory.write_obj(1u8, GuestAddress(RAM + 4)).unwrap();
    setup.executor.change(object, (PAGE_SIZE - 8, vec![9; 16]));
    setup.executor.change(other, (0, vec![9; 16]));
    *setup.watched.lock().unwrap() = (RAM, 8);
    setup.forget_seen();

    let signalled = [SessionEvent::FenceSignalled(point(1))];
    assert_eq!(setup.report(&signalled), signalled);
    let held = [
        RecordedRequest::ReadChanged(vec![object]),
        RecordedRequest::Hold(vec![0, 0, 0, 0, 1, 0, 0, 0]),
        RecordedRequest::Resume(vec![9, 9, 9, 9, 1, 9, 9, 9]),
    ];
    let message = "the bytes come back while the guest is held, and {other} is not bound";
    assert_eq!(setup.seen(), held, "{message}");
    assert_eq!(setup.guest(RAM + 0x2000 + PAGE_SIZE - 8, 8), [9; 8]);
    assert_eq!(setup.guest(RAM, 8), [9, 9, 9, 9, 1, 9, 9, 9]);
    assert_eq!(setup.guest(RAM + 8, 8), [0; 8]);

    setup.exec(queue);
    let written = RecordedRequest::Write(vec![(object, PAGE_SIZE + 4, vec![1])]);
    assert_eq!(setup.seen(), [written, RecordedRequest::Call(EXEC)]);
}

#[test]
fn a_reset_queue_brings_back_its_unreported_work_before_its_watch_fails() {
    let mut setup = Setup::new();
    let (object, other) = (
        setup.create(&[run(RAM, 1)]),
        setup.create(&[run(RAM + 0x1000, 1)]),
    );
    let (vm, other_vm) = (setup.vm(), setup.vm());
    setup.bind(vm, MAP, object, 0, PAGE_SIZE);
    setup.bind(other_vm, MAP, other, 0, PAGE_SIZE);
    let (queue, other_queue) = (setup.queue(vm), setup.queue(other_vm));
    setup.exec(queue);
    setup.exec(other_queue);
    setup.forget_seen();
    let memory = setup.memory.clone();
    let watch = |watch| QueueWatch {
        watch: WatchId(watch),
        queue,
    };
    setup
        .objects
        .watch_queue(&mut setup.executor, &memory, watch(9))
        .unwrap();
    assert!(matches!(
        setup
            .objects
            .watch_queue(&mut setup.executor, &memory, watch(9)),
        Err(Failure::Call(CallError::Refused(Errno::EBUSY)))
    ));
    setup.executor.change(object, (8, vec![9; 8]));
    *setup.watched.lock().unwrap() = (RAM + 8, 8);
    assert_eq!(setup.seen(), [RecordedRequest::WatchQueue(watch(1))]);

    let reset = [SessionEvent::WatchFired {
        watch: WatchId(1),
        result: Err(Errno::EIO),
    }];
    let reported = SessionEvent::WatchFired {
        watch: WatchId(9),
        result: Err(Errno::EIO),
    };
    assert_eq!(setup.report(&reset), [reported]);
    let held = [
        RecordedRequest::ReadChanged(vec![object]),
        RecordedRequest::Hold(vec![0; 8]),
        RecordedRequest::Resume(vec![9; 8]),
    ];
    assert_eq!(setup.seen(), held, "{other} runs on");
    assert_eq!(setup.guest(RAM + 8, 8), [9; 8]);
    let signalled = [SessionEvent::FenceSignalled(point(1))];
    assert_eq!(setup.report(&signalled), signalled);
    assert_eq!(setup.seen(), [], "the reset ended the work");

    setup.exec(queue);
    assert!(setup.executor.ended.insert(queue));
    setup.executor.change(object, (16, vec![7; 8]));
    *setup.watched.lock().unwrap() = (RAM + 16, 8);
    setup.forget_seen();
    assert!(matches!(
        setup
            .objects
            .watch_queue(&mut setup.executor, &memory, watch(9)),
        Err(Failure::Call(CallError::Refused(Errno::EIO)))
    ));
    let started = [
        RecordedRequest::WatchQueue(watch(2)),
        RecordedRequest::ReadChanged(vec![object]),
        RecordedRequest::Hold(vec![0; 8]),
        RecordedRequest::Resume(vec![7; 8]),
    ];
    assert_eq!(
        setup.seen(),
        started,
        "the bytes come back while the guest is held"
    );
    assert_eq!(setup.guest(RAM + 16, 8), [7; 8], "back before the failure");
}

#[test]
fn a_completion_brings_back_what_the_vm_mapped_when_the_work_went_out() {
    let mut setup = Setup::new();
    let (first, second) = (
        setup.create(&[run(RAM, 1)]),
        setup.create(&[run(RAM + 0x1000, 1)]),
    );
    let vm = setup.vm();
    setup.bind(vm, MAP, first, 0, PAGE_SIZE);
    let queue = setup.queue(vm);
    setup.exec(queue);
    setup.bind(vm, DRM_XE_VM_BIND_OP_UNMAP, 0, 0, PAGE_SIZE);
    setup.bind(vm, MAP, second, 0, PAGE_SIZE);
    setup.exec(queue);
    setup.forget_seen();

    let events = [1, 2].map(|at| SessionEvent::FenceSignalled(point(at)));
    assert_eq!(setup.report(&events), events);
    let read = BTreeSet::from([first, second]);
    let message = "one read-back each for both points";
    assert_eq!(read_changed(setup.seen()), read, "{message}");

    assert_eq!(setup.report(&events[..1]), events[..1]);
    assert_eq!(setup.seen(), [], "a point comes back once");
}

#[test]
fn a_host_object_that_the_guest_maps_while_work_runs_gets_what_the_work_wrote() {
    let mut setup = Setup::new();
    let object = setup.create_in_vram(1);
    let vm = setup.vm();
    setup.bind(vm, MAP, object, 0, PAGE_SIZE);
    let queue = setup.queue(vm);
    setup.exec(queue);
    let offset = setup.map(object).unwrap();
    setup.executor.change(object, (8, vec![6; 8]));
    setup.forget_seen();

    let signalled = [SessionEvent::FenceSignalled(point(1))];
    assert_eq!(setup.report(&signalled), signalled);
    let read = [
        RecordedRequest::ReadChanged(vec![object]),
        RecordedRequest::Hold(Vec::new()),
        RecordedRequest::Resume(Vec::new()),
    ];
    assert_eq!(setup.seen(), read, "the copy came after the exec");
    let mut bytes = [0; 16];
    setup
        .frontend
        .mapped_file(offset)
        .read_exact_at(&mut bytes, 0)
        .unwrap();
    assert_eq!(bytes[..8], [5; 8], "the copy has what the object had");
    assert_eq!(bytes[8..], [6; 8]);
}
