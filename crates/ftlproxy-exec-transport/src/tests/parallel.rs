// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, Barrier, mpsc};
use std::thread;

use ftlproxy_executor::{Events, Executor, SessionGroup, discard_events};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::{
    ChangeList, ExportId, Range, SessionEvent, SessionReply, SessionRequest, WatchId,
};
use ftlproxy_wire::{Errno, SessionFile};

use super::{
    ECHOED, NO_ARGS, NO_SEGMENTS, OBJECT, OBJECT_LEN, StandInExecutor, WAITS_AT_BARRIER,
    on_threads, open_sessions, watch, with_host_service,
};
use crate::Remote;

const SESSIONS: usize = 8;
const ROUNDS: usize = 64;
const CONTROL_CALLERS: usize = 4;

#[test]
fn the_sessions_of_a_client_run_on_the_host_service_at_once() {
    let executor = StandInExecutor {
        call_barrier: Some(Arc::new(Barrier::new(SESSIONS))),
        ..StandInExecutor::default()
    };
    let cycles = executor.barrier_cycles.clone();
    with_host_service(executor, |address| {
        let remote = Remote::connect(address).unwrap();
        on_threads(SESSIONS, |_| {
            let mut session = remote
                .open(
                    SessionGroup::distinct(),
                    discard_events(),
                    SessionFile::Render,
                )
                .unwrap();
            assert!(session.call(WAITS_AT_BARRIER, NO_ARGS, NO_SEGMENTS).is_ok());
        });
    });
    assert_eq!(*lock(&cycles), 1);
}

#[test]
fn sessions_on_many_threads_keep_their_requests_and_events_apart() {
    with_host_service(StandInExecutor::default(), |address| {
        let remote = Remote::connect(address).unwrap();
        on_threads(SESSIONS, |session| run_rounds(&remote, session));
        assert_eq!(open_sessions(&remote), 0);
    });
}

fn run_rounds(remote: &Remote, worker: usize) {
    let (sender, fired) = mpsc::channel();
    let events: Events = Arc::new(move |event| sender.send(event).unwrap());
    let mut session = remote
        .open(SessionGroup::distinct(), events, SessionFile::Render)
        .unwrap();
    for round in 0..ROUNDS {
        let mark = u8::try_from((worker * ROUNDS + round) % usize::from(u8::MAX)).unwrap();
        let bytes = [mark; OBJECT_LEN];
        let mut changes = ChangeList::<Vec<u8>>::new();
        changes.push(OBJECT, 0, &bytes).unwrap();
        assert_eq!(
            session
                .run(SessionRequest::Write(changes.shared()))
                .unwrap(),
            SessionReply::Done
        );
        let whole = Range {
            object: OBJECT,
            offset: 0,
            len: u32::try_from(OBJECT_LEN).unwrap(),
        };
        assert_eq!(
            session.run(SessionRequest::Read(whole)).unwrap(),
            SessionReply::Bytes(bytes.to_vec())
        );
        let echoed = session.call(ECHOED, &bytes[..2], &bytes).unwrap();
        assert_eq!(echoed.called.args, bytes[..2]);
        assert_eq!(echoed.called.result, Ok(bytes.to_vec()));
        let id = u32::try_from(round).unwrap();
        assert_eq!(
            session.run(SessionRequest::Watch(watch(id))).unwrap(),
            SessionReply::Done
        );
        assert_eq!(
            fired.recv(),
            Ok(SessionEvent::WatchFired {
                watch: WatchId(id),
                result: Ok(()),
            })
        );
    }
}

#[test]
fn control_requests_of_one_client_run_on_the_host_service_at_once() {
    let callers = thread::available_parallelism().unwrap().get();
    let executor = StandInExecutor {
        health_barrier: Some(Arc::new(Barrier::new(callers))),
        ..StandInExecutor::default()
    };
    let cycles = executor.barrier_cycles.clone();
    with_host_service(executor, |address| {
        let remote = Remote::connect(address).unwrap();
        on_threads(callers, |_| assert!(remote.status().is_ok()));
    });
    assert_eq!(*lock(&cycles), 1);
}

#[test]
fn releases_from_many_threads_each_release_their_own_export_once() {
    with_host_service(StandInExecutor::default(), |address| {
        let remote = Remote::connect(address).unwrap();
        let mut session = remote
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        let exports: Vec<ExportId> = (0..CONTROL_CALLERS * 2)
            .map(|_| session.export(OBJECT).unwrap())
            .collect();
        on_threads(exports.len(), |thread| {
            let export = exports[thread];
            assert_eq!(remote.status().unwrap().sessions, 1);
            assert_eq!(remote.release_export(export), Ok(()));
            assert_eq!(remote.release_export(export), Err(Errno::ENOENT));
        });
    });
}
