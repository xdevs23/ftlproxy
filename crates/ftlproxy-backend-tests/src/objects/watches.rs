// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::os::unix::fs::FileExt;

use ftlproxy_executor::CallError;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Compare, ObjectId, QueueWatch, SessionEvent, Watch, WatchId};
use ftlproxy_xe::testing::EXEC_QUEUE_DESTROY;
use vm_memory::{Bytes, GuestAddress};

use super::recording_session::{RecordedRequest, fired, point, read_changed};
use super::setup::{LongRunning, Setup, long_running, run};
use super::{MAP, PAGE_SIZE, RAM};

#[test]
fn a_watch_writes_its_object_first_and_fires_back_its_object_and_the_vms_that_map_it() {
    let mut setup = Setup::new();
    let fence = setup.create(&[run(RAM, 1)]);
    let target = setup.create_in_vram(1);
    let alone = setup.create(&[run(RAM + 0x1000, 1)]);
    let vm = setup.vm();
    setup.bind(vm, MAP, fence, 0, PAGE_SIZE);
    setup.bind(vm, MAP, target, 0x1_0000, PAGE_SIZE);
    let offset = setup.map(target).unwrap();
    let watch = Watch {
        watch: WatchId(1),
        object: ObjectId::new(fence).unwrap(),
        offset: 64,
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: None,
    };
    setup
        .memory
        .write_obj(2u64, GuestAddress(RAM + 64))
        .unwrap();
    setup.forget_seen();
    let memory = setup.memory.clone();
    setup
        .objects
        .watch(&mut setup.executor, &memory, watch)
        .unwrap();
    let written = RecordedRequest::Write(vec![(fence, 64, vec![2])]);
    assert_eq!(setup.seen(), [written, RecordedRequest::Watch(watch)]);
    setup.executor.change(target, (8, vec![6; 8]));

    let fired = [SessionEvent::WatchFired {
        watch: WatchId(1),
        result: Ok(()),
    }];
    assert_eq!(setup.report(&fired), fired);
    let read = [
        RecordedRequest::ReadChanged(vec![fence, target]),
        RecordedRequest::Hold(Vec::new()),
        RecordedRequest::Resume(Vec::new()),
    ];
    assert_eq!(setup.seen(), read, "{alone} is in no VM");
    let mut bytes = [0; 16];
    setup
        .frontend
        .mapped_file(offset)
        .read_exact_at(&mut bytes, 0)
        .unwrap();
    assert_eq!(bytes[8..], [6; 8]);
    assert_eq!(bytes[..8], [5; 8], "the copy has what the object had");

    assert_eq!(setup.report(&fired), [], "a watch fires once");
    assert_eq!(setup.seen(), []);
}

#[test]
fn the_firing_of_a_cancelled_watch_does_not_reach_the_guest() {
    let mut setup = Setup::new();
    let fence = setup.create(&[run(RAM, 1)]);
    let watch = Watch {
        watch: WatchId(1),
        object: ObjectId::new(fence).unwrap(),
        offset: 0,
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: None,
    };
    let memory = setup.memory.clone();
    setup
        .objects
        .watch(&mut setup.executor, &memory, watch)
        .unwrap();
    setup
        .objects
        .cancel_watch(&mut setup.executor, WatchId(1))
        .unwrap();
    setup.forget_seen();

    let fired = SessionEvent::WatchFired {
        watch: WatchId(1),
        result: Ok(()),
    };
    let signalled = SessionEvent::FenceSignalled(point(1));
    assert_eq!(setup.report(&[fired, signalled]), [signalled]);
    assert_eq!(setup.seen(), []);
}

#[test]
fn destroying_a_queue_fails_the_watches_of_the_guest_on_it_after_the_read_back() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM, 1)]);
    let vm = setup.vm();
    setup.bind(vm, MAP, object, 0, PAGE_SIZE);
    let (queue, other) = (setup.queue(vm), setup.queue(vm));
    setup.exec(queue);
    let memory = setup.memory.clone();
    let on_value = |watch, queue| Watch {
        watch: WatchId(watch),
        object: ObjectId::new(object).unwrap(),
        offset: 8,
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: Some(queue),
    };
    for watch in [on_value(1, queue), on_value(2, other)] {
        setup
            .objects
            .watch(&mut setup.executor, &memory, watch)
            .unwrap();
    }
    let on_queue = QueueWatch {
        watch: WatchId(3),
        queue,
    };
    setup
        .objects
        .watch_queue(&mut setup.executor, &memory, on_queue)
        .unwrap();
    setup.executor.change(object, (8, vec![1; 8]));
    *setup.watched.lock().unwrap() = (RAM + 8, 8);
    setup.forget_seen();

    let failed = [fired(1, Err(Errno::EIO)), fired(3, Err(Errno::EIO))];
    assert_eq!(setup.try_destroy(queue).unwrap(), failed.to_vec());
    let destroyed = [
        RecordedRequest::Call(EXEC_QUEUE_DESTROY),
        RecordedRequest::Cancel(WatchId(1)),
        RecordedRequest::Cancel(WatchId(3)),
        RecordedRequest::ReadChanged(vec![object]),
        RecordedRequest::Hold(vec![0; 8]),
        RecordedRequest::Resume(vec![1; 8]),
    ];
    let message = "the watch on the other queue runs on, and the work is back first";
    assert_eq!(setup.seen(), destroyed, "{message}");

    let late = [fired(1, Err(Errno::EIO)), fired(3, Err(Errno::EIO))];
    assert_eq!(setup.report(&late), [], "the watches ended with the queue");
    assert_eq!(setup.report(&[fired(2, Ok(()))]), [fired(2, Ok(()))]);
}

#[test]
fn a_watch_of_a_value_that_its_queue_fails_brings_back_the_work_of_the_queue() {
    let mut setup = Setup::new();
    let (watched, written) = (
        setup.create(&[run(RAM, 1)]),
        setup.create(&[run(RAM + 0x1000, 1)]),
    );
    let (vm, other_vm) = (setup.vm(), setup.vm());
    setup.bind(vm, MAP, watched, 0, PAGE_SIZE);
    setup.bind(other_vm, MAP, written, 0, PAGE_SIZE);
    let queue = setup.queue(other_vm);
    setup.exec(queue);
    let watch = Watch {
        watch: WatchId(9),
        object: ObjectId::new(watched).unwrap(),
        offset: 0,
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: Some(queue),
    };
    let memory = setup.memory.clone();
    setup
        .objects
        .watch(&mut setup.executor, &memory, watch)
        .unwrap();
    setup.forget_seen();

    let reset = Err(Errno::EIO);
    assert_eq!(setup.report(&[fired(1, reset)]), [fired(9, reset)]);
    let read = BTreeSet::from([watched, written]);
    let message = format!("{written} is in no VM that maps {watched}");
    assert_eq!(read_changed(setup.seen()), read, "{message}");
    let signalled = [SessionEvent::FenceSignalled(point(1))];
    assert_eq!(setup.report(&signalled), signalled);
    assert_eq!(setup.seen(), [], "the reset ended the work");
}

#[test]
fn a_watch_of_the_guest_fires_with_the_id_of_the_guest() {
    let LongRunning {
        mut setup,
        fence,
        queue,
        ..
    } = long_running();
    setup.submit(queue, 1, Some((0x1_0000, 1)));
    let watch = Watch {
        watch: WatchId(1),
        object: ObjectId::new(fence).unwrap(),
        offset: 8,
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: None,
    };
    let memory = setup.memory.clone();
    setup
        .objects
        .watch(&mut setup.executor, &memory, watch)
        .unwrap();
    let again = setup.objects.watch(&mut setup.executor, &memory, watch);
    assert!(matches!(again, Err(CallError::Refused(Errno::EBUSY))));
    let on_executor = Watch {
        watch: WatchId(2),
        ..watch
    };
    assert_eq!(
        setup.seen().last(),
        Some(&RecordedRequest::Watch(on_executor))
    );

    let reset = Err(Errno::EIO);
    let reported = setup.report(&[fired(2, reset), fired(1, reset)]);
    assert_eq!(reported, [fired(1, reset)]);
    setup.forget_seen();
    setup
        .objects
        .cancel_watch(&mut setup.executor, WatchId(1))
        .unwrap();
    assert_eq!(setup.seen(), [], "the watch fired");
}
