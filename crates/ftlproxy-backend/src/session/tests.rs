// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::thread;

use ftlproxy_backend_objects::{Failure, MapRefusal};
use ftlproxy_executor::{DeferredBind, Denied, Session};
use ftlproxy_log::{Event as LogEvent, Log, RegionMapFailure, RegionMapOutcome, RegionStep};
use ftlproxy_wire::session::{Executed, ObjectId};
use ftlproxy_wire::{Called, Errno, RequestId, SessionId};

use super::SessionThread;
use crate::bench::Bench;
use crate::bind_worker::{BindWorker, BindWorkerContext, PendingBind};
use crate::delivery::Rings;
use ftlproxy_backend_test_support::NoIoctls;

impl Bench {
    fn logged_for(&self, session: u32, failure: Failure) -> Vec<LogEvent> {
        let rings = Rings::new(&self.vrings, &self.device.shared);
        let display = self.device.current_display();
        let lost = Arc::new(AtomicBool::new(false));
        let session_open = Arc::new(AtomicBool::new(true));
        let generation = self.generation();
        let bind_worker = BindWorker::new(BindWorkerContext {
            session: SessionId(1),
            executor: SessionId(session),
            generation,
            lost: lost.clone(),
            session_open: session_open.clone(),
            display: display.clone(),
            rings: rings.clone(),
        });
        let mut thread: SessionThread<'_, NoIoctls, dyn Session> = SessionThread {
            id: SessionId(1),
            generation,
            executor: SessionId(session),
            bind_worker,
            open: None,
            lost,
            session_open,
            display,
            rings: &rings,
        };
        thread.fail(failure);
        let records = Log::read(self.log.path()).unwrap();
        records.into_iter().map(|record| record.event).collect()
    }
}

#[test]
fn a_call_that_the_objects_refused_is_logged_as_refused() {
    let failure = Failure::Refused {
        nr: 0x45,
        selector: Some(2),
        errno: Errno::EINVAL,
    };
    let logged = Bench::new().logged_for(7, failure);
    let call = LogEvent::CallRefused {
        session: 7,
        nr: 0x45,
        selector: Some(2),
        errno: Errno::EINVAL.get(),
    };
    assert_eq!(logged, [call]);
}

#[test]
fn a_map_that_the_objects_refused_is_logged_as_a_failed_map_of_the_region() {
    let failure = Failure::MapRefused {
        object: ObjectId::new(3).unwrap(),
        refusal: MapRefusal::UnknownObject,
    };
    let logged = Bench::new().logged_for(7, failure);
    let failed = LogEvent::Region {
        session: 7,
        object: 3,
        step: RegionStep::Map(RegionMapOutcome::Failed {
            errno: Errno::EINVAL.get(),
            cause: RegionMapFailure::UnknownObject,
        }),
    };
    assert_eq!(logged, [failed]);
}

#[test]
fn a_call_that_the_executor_denied_is_not_logged_again() {
    let failure = Failure::Call(Denied::Reserved.into());
    assert_eq!(Bench::new().logged_for(7, failure), []);
}

#[test]
fn bind_worker_drain_blocks_until_in_flight_bind_completes() {
    let bench = Bench::new();
    let rings = Rings::new(&bench.vrings, &bench.device.shared);
    let mut worker = BindWorker::new(BindWorkerContext {
        session: SessionId(1),
        executor: SessionId(1),
        generation: bench.generation(),
        lost: Arc::new(AtomicBool::new(false)),
        session_open: Arc::new(AtomicBool::new(true)),
        display: bench.device.current_display(),
        rings,
    });

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (bind_done_tx, bind_done_rx) = mpsc::channel();
    let bind = DeferredBind::new(move || {
        entered_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        bind_done_tx.send(()).unwrap();
        Ok(())
    });

    worker.submit(PendingBind {
        chain: bench.request_chain(),
        request: RequestId(1),
        executed: Executed {
            called: Called {
                result: Ok(Vec::new()),
                args: Vec::new(),
            },
            fence: None,
            banned_queue: None,
        },
        bind,
    });
    entered_rx.recv().unwrap();

    let (before_drain_tx, before_drain_rx) = mpsc::channel();
    let (after_drain_tx, after_drain_rx) = mpsc::channel();
    let drainer = thread::spawn(move || {
        before_drain_tx.send(()).unwrap();
        worker.drain();
        assert!(
            bind_done_rx.try_recv().is_ok(),
            "in-flight deferred bind must complete before drain returns"
        );
        after_drain_tx.send(()).unwrap();
    });
    before_drain_rx.recv().unwrap();

    assert!(
        after_drain_rx.try_recv().is_err(),
        "drain must remain blocked while deferred bind is in flight"
    );

    release_tx.send(()).unwrap();
    after_drain_rx.recv().unwrap();
    drainer.join().unwrap();
}
