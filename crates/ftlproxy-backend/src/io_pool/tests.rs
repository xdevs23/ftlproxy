// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroUsize;
use std::os::unix::thread::RawPthread;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::thread;

use ftlproxy_backend_objects::CallRefs;
use ftlproxy_executor::{CallError, CancelFlag, PendingCall};
use ftlproxy_log::{Event as LogEvent, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::{Executed, ObjectId, QueueId, VmId};
use ftlproxy_wire::{Called, Errno, RequestId, SessionId};

use super::{IoPool, SessionIo};
use crate::bench::Bench;
use crate::delivery::Rings;
use crate::session::SessionContext;

fn ok_executed() -> Executed<Vec<u8>> {
    Executed {
        called: Called {
            result: Ok(Vec::new()),
            args: Vec::new(),
        },
        fence: None,
        banned_queue: None,
        bind_queue: None,
    }
}

fn make_session_io(bench: &Bench, pool: &Arc<IoPool>, generation: u64) -> Arc<SessionIo> {
    let rings = Rings::new(&bench.vrings, &bench.device.shared);
    Arc::new(SessionIo::new(
        pool.clone(),
        SessionContext {
            session: SessionId(1),
            executor: SessionId(1),
            generation,
            lost: Arc::new(AtomicBool::new(false)),
            session_open: Arc::new(AtomicBool::new(true)),
            display: bench.device.current_display(),
            rings,
        },
    ))
}

#[test]
fn io_pool_scales_past_warm_workers_and_drains_cleanly() {
    let warm = thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let count = warm + 2;
    let bench = Bench::new();
    let pool = IoPool::new(bench.device.shared.clone());
    assert_eq!(pool.warm_workers, warm);
    let session_io = make_session_io(&bench, &pool, bench.generation());

    let barrier = Arc::new(Barrier::new(count));
    let leaders = Arc::new(AtomicUsize::new(0));
    let obj = ObjectId::new(1).unwrap();
    for index in 0..count {
        let barrier = barrier.clone();
        let leaders = leaders.clone();
        let pending = PendingCall::new(
            move |_| {
                if barrier.wait().is_leader() {
                    assert_eq!(leaders.fetch_add(1, Ordering::AcqRel), 0);
                }
                Ok(ok_executed())
            },
            None,
            None,
        );
        session_io.submit(
            bench.request_chain(),
            RequestId(100 + index as u64),
            pending,
            CallRefs {
                objects: vec![obj],
                queues: Vec::new(),
                vms: Vec::new(),
            },
        );
    }
    session_io.drain_object(obj).unwrap();
    assert_eq!(leaders.load(Ordering::Acquire), 1);

    {
        let state = lock(&pool.state);
        assert!(
            state.total_workers <= warm,
            "excess workers must exit back down to <= warm_workers"
        );
        assert!(state.workers.len() <= warm);
        assert_eq!(state.exited.len(), 2);
    }

    let obj2 = ObjectId::new(2).unwrap();
    session_io.submit(
        bench.request_chain(),
        RequestId(200),
        PendingCall::new(|_| Ok(ok_executed()), None, None),
        CallRefs {
            objects: vec![obj2],
            queues: Vec::new(),
            vms: Vec::new(),
        },
    );
    session_io.drain_object(obj2).unwrap();

    {
        let state = lock(&pool.state);
        assert!(state.total_workers <= warm);
        assert!(state.workers.len() <= warm);
        assert!(
            state.exited.is_empty(),
            "subsequent submission must reap exited excess workers"
        );
    }

    drop(session_io);
    pool.shutdown();
}

fn assert_drain_blocks_until_referenced_call_completes(
    refs: CallRefs,
    drain_unrelated: impl FnOnce(&SessionIo) -> Result<(), CallError>,
    drain_target: impl FnOnce(&SessionIo) -> Result<(), CallError> + Send + 'static,
) {
    let bench = Bench::new();
    let pool = IoPool::new(bench.device.shared.clone());
    let session_io = make_session_io(&bench, &pool, bench.generation());

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (call_done_tx, call_done_rx) = mpsc::channel();
    let pending = PendingCall::new(
        move |_| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            call_done_tx.send(()).unwrap();
            Ok(ok_executed())
        },
        None,
        None,
    );
    session_io.submit(bench.request_chain(), RequestId(1), pending, refs);
    entered_rx.recv().unwrap();

    drain_unrelated(&session_io).unwrap();

    let (before_drain_tx, before_drain_rx) = mpsc::channel();
    let (after_drain_tx, after_drain_rx) = mpsc::channel();
    let drainer_io = session_io.clone();
    let drainer = thread::spawn(move || {
        before_drain_tx.send(()).unwrap();
        drain_target(&drainer_io).unwrap();
        assert!(
            call_done_rx.try_recv().is_ok(),
            "in-flight call must complete before drain returns"
        );
        after_drain_tx.send(()).unwrap();
    });
    before_drain_rx.recv().unwrap();

    assert!(
        after_drain_rx.try_recv().is_err(),
        "drain must remain blocked while referenced call is in flight"
    );

    release_tx.send(()).unwrap();
    after_drain_rx.recv().unwrap();
    drainer.join().unwrap();

    drop(session_io);
    pool.shutdown();
}

#[test]
fn session_io_drain_object_blocks_until_referenced_call_completes() {
    let obj1 = ObjectId::new(1).unwrap();
    let obj2 = ObjectId::new(2).unwrap();
    assert_drain_blocks_until_referenced_call_completes(
        CallRefs {
            objects: vec![obj1],
            queues: Vec::new(),
            vms: Vec::new(),
        },
        |io| io.drain_object(obj2),
        move |io| io.drain_object(obj1),
    );
}

#[test]
fn session_io_drain_vm_blocks_until_referenced_call_completes() {
    let vm1 = VmId::new(1).unwrap();
    let vm2 = VmId::new(2).unwrap();
    assert_drain_blocks_until_referenced_call_completes(
        CallRefs {
            objects: Vec::new(),
            queues: Vec::new(),
            vms: vec![vm1],
        },
        |io| io.drain_vm(vm2),
        move |io| io.drain_vm(vm1),
    );
}

#[test]
fn session_io_drain_queue_blocks_until_referenced_call_completes() {
    let q1 = QueueId::new(1).unwrap();
    let q2 = QueueId::new(2).unwrap();
    assert_drain_blocks_until_referenced_call_completes(
        CallRefs {
            objects: Vec::new(),
            queues: vec![q1],
            vms: Vec::new(),
        },
        |io| io.drain_queue(q2),
        move |io| io.drain_queue(q1),
    );
}

#[test]
fn io_pool_cancel_before_cancels_disarms_and_interrupts_without_dropping_session_io() {
    let bench = Bench::new();
    let pool = IoPool::new(bench.device.shared.clone());
    let session_io = make_session_io(&bench, &pool, 1);

    let (entered_tx, entered_rx) = mpsc::channel();
    let (wake_tx, wake_rx) = mpsc::channel();
    let (interrupted_tx, interrupted_rx) = mpsc::channel();
    let disarmed = Arc::new(AtomicBool::new(false));
    let disarm_flag = disarmed.clone();
    let wake_tx = Mutex::new(Some(wake_tx));
    let interrupted_tx = Mutex::new(Some(interrupted_tx));
    let disarmed_at_interrupt = Arc::new(AtomicBool::new(false));
    let seen_disarmed = disarmed_at_interrupt.clone();

    let obj = ObjectId::new(7).unwrap();
    let pending = PendingCall::new(
        move |cancel: &CancelFlag| {
            entered_tx.send(()).unwrap();
            wake_rx.recv().unwrap();
            assert!(
                cancel.is_cancelled(),
                "cancel_before must set CancelFlag before interrupting"
            );
            Err(CallError::Refused(Errno::ECANCELED))
        },
        Some(Arc::new(move |tid: RawPthread| {
            seen_disarmed.store(disarmed.load(Ordering::SeqCst), Ordering::SeqCst);
            if let Some(tx) = lock(&interrupted_tx).take() {
                tx.send(tid).unwrap();
            }
            if let Some(tx) = lock(&wake_tx).take() {
                tx.send(()).unwrap();
            }
            Ok(())
        })),
        Some(Arc::new(move || {
            disarm_flag.store(true, Ordering::SeqCst);
        })),
    );

    session_io.submit(
        bench.request_chain(),
        RequestId(1),
        pending,
        CallRefs {
            objects: vec![obj],
            queues: Vec::new(),
            vms: Vec::new(),
        },
    );
    entered_rx.recv().unwrap();

    // SessionIo is kept alive across cancel_before; cancellation must come from cancel_before.
    pool.cancel_before(2);

    let tid = interrupted_rx.recv().unwrap();
    assert_ne!(tid, 0, "cancel_before must interrupt the active worker tid");
    assert!(
        disarmed_at_interrupt.load(Ordering::SeqCst),
        "disarm must run before interrupt"
    );
    session_io.drain_object(obj).unwrap();

    drop(session_io);
    pool.shutdown();
}

#[test]
fn io_pool_runs_cancelled_pending_call_so_result_wrappers_execute() {
    let bench = Bench::new();
    let pool = IoPool::new(bench.device.shared.clone());
    let session_io = make_session_io(&bench, &pool, bench.generation());
    let observed = Arc::new(Mutex::new(None));
    let observed_in_wrapper = observed.clone();
    let obj = ObjectId::new(9).unwrap();

    let pending = PendingCall::new(
        move |cancel: &CancelFlag| {
            if cancel.is_cancelled() {
                return Err(CallError::Refused(Errno::ECANCELED));
            }
            Ok(ok_executed())
        },
        None,
        None,
    )
    .map_result(move |result| {
        let errno = result.as_ref().err().map(CallError::errno);
        *lock(&observed_in_wrapper) = Some(errno);
        result
    });

    let cancel = CancelFlag::new();
    cancel.cancel();
    let task_id = pool.next_task_id();
    {
        let mut in_flight = lock(&session_io.in_flight);
        assert!(
            in_flight
                .entries
                .insert(
                    task_id,
                    super::InFlightEntry {
                        refs: CallRefs {
                            objects: vec![obj],
                            queues: Vec::new(),
                            vms: Vec::new(),
                        },
                        cancel: cancel.clone(),
                        disarm: None,
                    },
                )
                .is_none()
        );
    }
    pool.submit(super::PoolTask {
        task_id,
        context: session_io.context.clone(),
        chain: bench.request_chain(),
        request: RequestId(2),
        call: pending,
        cancel,
        in_flight: session_io.in_flight.clone(),
        drained: session_io.drained.clone(),
    });
    session_io.drain_object(obj).unwrap();
    assert_eq!(*lock(&observed), Some(Some(Errno::ECANCELED)));

    drop(session_io);
    pool.shutdown();
}

#[test]
fn io_pool_reports_non_esrch_interrupt_errors_and_ignores_esrch() {
    let bench = Bench::new();
    let pool = IoPool::new(bench.device.shared.clone());
    let session_io = make_session_io(&bench, &pool, 1);

    let (entered1_tx, entered1_rx) = mpsc::channel();
    let (wake1_tx, wake1_rx) = mpsc::channel();
    let wake1_tx = Mutex::new(Some(wake1_tx));
    let obj1 = ObjectId::new(1).unwrap();
    session_io.submit(
        bench.request_chain(),
        RequestId(1),
        PendingCall::new(
            move |_| {
                entered1_tx.send(()).unwrap();
                wake1_rx.recv().unwrap();
                Err(CallError::Refused(Errno::ECANCELED))
            },
            Some(Arc::new(move |_| {
                if let Some(tx) = lock(&wake1_tx).take() {
                    tx.send(()).unwrap();
                }
                Err(Errno::ESRCH)
            })),
            None,
        ),
        CallRefs {
            objects: vec![obj1],
            queues: Vec::new(),
            vms: Vec::new(),
        },
    );
    entered1_rx.recv().unwrap();
    pool.cancel_before(2);
    session_io.drain_object(obj1).unwrap();

    let records = Log::read(bench.log.path()).unwrap();
    assert!(
        !records
            .iter()
            .any(|r| matches!(r.event, LogEvent::RequestFailed { .. })),
        "ESRCH from interrupt must not be logged as a failure"
    );

    let (entered2_tx, entered2_rx) = mpsc::channel();
    let (wake2_tx, wake2_rx) = mpsc::channel();
    let wake2_tx = Mutex::new(Some(wake2_tx));
    let obj2 = ObjectId::new(2).unwrap();
    session_io.submit(
        bench.request_chain(),
        RequestId(2),
        PendingCall::new(
            move |_| {
                entered2_tx.send(()).unwrap();
                wake2_rx.recv().unwrap();
                Err(CallError::Refused(Errno::ECANCELED))
            },
            Some(Arc::new(move |_| {
                if let Some(tx) = lock(&wake2_tx).take() {
                    tx.send(()).unwrap();
                }
                Err(Errno::EPERM)
            })),
            None,
        ),
        CallRefs {
            objects: vec![obj2],
            queues: Vec::new(),
            vms: Vec::new(),
        },
    );
    entered2_rx.recv().unwrap();
    pool.cancel_before(3);
    session_io.drain_object(obj2).unwrap();

    let records = Log::read(bench.log.path()).unwrap();
    assert!(
        records
            .iter()
            .any(|r| matches!(r.event, LogEvent::RequestFailed { .. })),
        "non-ESRCH interrupt error must be reported to the log"
    );

    drop(session_io);
    pool.shutdown();
}
