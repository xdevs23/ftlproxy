// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_backend_objects::{Failure, Guest, HoldTimes, Objects, SessionPeers};
use ftlproxy_executor::CallError;
use ftlproxy_log::{CompletionStep, RecordedId};
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{QueueWatch, SessionEvent, WatchId};
use ftlproxy_xe::nr::{EXEC_QUEUE_CREATE, VM_CREATE};

use super::recording_session::{QUEUE, fired, point};
use super::setup::{Setup, run};
use super::{MAP, PAGE_SIZE, RAM};
use crate::{unshared, xe_vendor};

struct Reset;

impl Guest for Reset {
    fn hold(&self) -> Result<(), Errno> {
        Err(Errno::ECANCELED)
    }

    fn resume(&self, _: HoldTimes) {
        panic!("a hold that failed is not resumed");
    }
}

#[test]
fn bytes_come_back_to_a_guest_that_is_held_or_not_at_all() {
    let mut setup = Setup::new();
    let residency = Arc::new(Mirrored);
    setup.objects = Objects::new(
        xe_vendor(),
        residency,
        None,
        None,
        Box::new(Reset),
        SessionPeers {
            shares: unshared(),
            listed: crate::listed_alone(),
        },
        Arc::default(),
    );
    let object = setup.create(&[run(RAM, 1)]);
    let vm = setup.vm();
    setup.bind(vm, MAP, object, 0, PAGE_SIZE);
    let queue = setup.queue(vm);
    setup.exec(queue);
    setup.executor.change(object, (0, vec![9; 8]));

    let memory = setup.memory.clone();
    let events = vec![SessionEvent::FenceSignalled(point(1))];
    let reported = setup.objects.reported(&mut setup.executor, &memory, events);
    assert!(reported.is_err_and(|failure| lost_in_read_back(&failure, Errno::ECANCELED)));
    assert_eq!(setup.guest(RAM, 8), [0; 8], "the guest was not held");
}

fn lost_in_read_back(failure: &Failure, errno: Errno) -> bool {
    matches!(
        failure,
        Failure::Completion {
            step: CompletionStep::ReadBack,
            error: Some(CallError::Refused(refused)),
        } if *refused == errno
    )
}

#[test]
fn a_read_back_that_fails_loses_the_session_whatever_ended_the_work() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM, 1)]);
    let vm = setup.vm();
    setup.bind(vm, MAP, object, 0, PAGE_SIZE);
    let queue = setup.queue(vm);
    setup.exec(queue);
    setup.executor.refused_reads = Some(Errno::EFAULT);
    let memory = setup.memory.clone();
    let watch = QueueWatch {
        watch: WatchId(9),
        queue,
    };
    setup
        .objects
        .watch_queue(&mut setup.executor, &memory, watch)
        .unwrap();

    let reported = setup.objects.reported(
        &mut setup.executor,
        &memory,
        vec![fired(1, Err(Errno::EIO))],
    );
    let lost = |failure: Failure| lost_in_read_back(&failure, Errno::EFAULT);
    assert!(reported.is_err_and(lost), "a fired watch");

    setup.exec(queue);
    assert!(setup.executor.ended.insert(queue));
    let started = setup
        .objects
        .watch_queue(&mut setup.executor, &memory, watch);
    let message = "a watch that fails to start";
    assert!(started.is_err_and(lost), "{message}");

    setup.exec(queue);
    let destroyed = setup.try_destroy(queue);
    assert!(destroyed.is_err_and(lost), "a destroy");
}

#[test]
fn an_exec_without_a_point_in_a_vm_that_signals_points_loses_the_session() {
    let mut setup = Setup::new();
    let vm = setup.vm();
    let queue = setup.queue(vm);
    assert!(setup.executor.long_running.insert(vm));
    assert!(matches!(
        setup.try_submit(queue, 1, None),
        Err(Failure::Completion {
            step: CompletionStep::Reply,
            error: None,
        })
    ));
}

#[test]
fn a_vm_or_a_queue_whose_id_the_records_have_loses_the_session() {
    let mut setup = Setup::new();
    let vm = setup.vm();
    setup.executor.vms = 0;
    let create = DrmXeVmCreate::default();
    assert!(matches!(
        setup.call(VM_CREATE, &create, &[], None),
        Err(Failure::RecordsDiverged {
            nr: VM_CREATE,
            created: RecordedId::Vm(7),
        })
    ));

    assert_eq!(setup.queue(vm).get(), QUEUE);
    setup.executor.queues.clear();
    assert!(matches!(
        setup.try_queue(vm),
        Err(Failure::RecordsDiverged {
            nr: EXEC_QUEUE_CREATE,
            created: RecordedId::Queue(QUEUE),
        })
    ));
}

#[test]
fn an_exec_with_the_point_of_work_that_did_not_complete_loses_the_session() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM, 1)]);
    let vm = setup.vm();
    setup.bind(vm, MAP, object, 0, PAGE_SIZE);
    let queue = setup.queue(vm);
    setup.exec(queue);
    setup.executor.points = 0;
    assert!(matches!(
        setup.try_submit(queue, 1, None),
        Err(Failure::Completion {
            step: CompletionStep::Reply,
            error: None,
        })
    ));
}
