// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_log::{Event as LogEvent, Log};
use ftlproxy_wire::session::{Compare, ObjectId, SessionVm, VmId, Watch, WatchId};
use ftlproxy_wire::{Errno, Event, Loss, Reply, Request, RequestId, SessionId};
use vhost::VhostBackend;
use vm_memory::Bytes;

use super::driver::REPLY_LEN;
use super::fake::{
    BLOCK, ECHO, FILE_VM_BIND_QUEUE, LOSE, LOSE_LATER, PANIC, SIGNAL, gated_executor, point_2,
};
use super::{call, connect, echoed, failed, reply, serve};

#[test]
fn the_device_answers_requests_through_the_vhost_user_protocol() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let mut frame = driver.request(1, &Request::Hello { version: 1 });
    let Reply::Identity(identity) = reply(&mut frame, 1) else {
        panic!("Hello returns the identity");
    };
    assert_eq!(&identity.device.drm.name[..], b"fake");

    let session = driver.open(2);
    assert!(echoed(&mut driver.request(3, &call(session, ECHO)), 3));
    let mut frame = driver.request(4, &call(SessionId(99), ECHO));
    assert_eq!(failed(&mut frame, 4), Some(Errno::EINVAL));
    let mut frame = driver.request(5, &Request::CloseSession { session });
    assert!(matches!(reply(&mut frame, 5), Reply::SessionClosed));
    let mut frame = driver.request(6, &call(session, ECHO));
    assert_eq!(failed(&mut frame, 6), Some(Errno::EINVAL));
}

#[test]
fn a_request_in_a_table_of_indirect_descriptors_is_answered() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let session = driver.open(1);
    let mut frame = Vec::new();
    call(session, ECHO)
        .encode(RequestId(2), &mut frame)
        .unwrap();
    let mut buffers = Vec::new();
    for piece in frame.chunks(8) {
        let len = u32::try_from(piece.len()).unwrap();
        let at = driver.buffer(len);
        driver.memory.write_slice(piece, at).unwrap();
        buffers.push((at, len, false));
    }
    buffers.push((driver.buffer(REPLY_LEN), REPLY_LEN, true));
    driver.post_indirect(0, &buffers);
    assert!(echoed(&mut driver.used(0), 2));
}

#[test]
fn a_confirmation_of_a_hold_is_answered_while_the_session_runs_a_call() {
    let (executor, gate) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let session = driver.open(1);
    driver.send(2, &call(session, BLOCK));
    gate.entered.recv().unwrap();
    let mut frame = driver.request(3, &Request::HoldAck(session));
    assert!(matches!(reply(&mut frame, 3), Reply::Held));
    gate.release.send(()).unwrap();
    assert!(echoed(&mut driver.used(0), 2));
}

#[test]
fn a_lost_session_is_reported_on_the_event_queue() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let event = driver.buffer(64);
    driver.post(1, &[(event, 64, true)]);
    let session = driver.open(1);
    let mut frame = driver.request(2, &call(session, LOSE));
    assert_eq!(failed(&mut frame, 2), Some(Errno::ECANCELED));
    let mut frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut frame),
        Ok(Event::Lost(Loss::Session {
            session,
            reason: Errno::ECANCELED
        }))
    );
}

#[test]
fn the_events_of_a_session_reach_the_guest_after_the_reply_that_caused_them() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    for _ in 0..3 {
        let event = driver.buffer(64);
        driver.post(1, &[(event, 64, true)]);
    }
    let session = driver.open(1);
    assert!(echoed(&mut driver.request(2, &call(session, SIGNAL)), 2));
    let signalled = Event::FenceSignalled {
        session,
        fence: point_2(),
    };
    assert_eq!(Event::decode(&mut driver.used(1)), Ok(signalled));

    let watch = Watch {
        watch: WatchId(7),
        object: ObjectId::new(1).unwrap(),
        offset: 0,
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: None,
    };
    let mut frame = driver.request(3, &Request::Watch { session, watch });
    assert!(matches!(reply(&mut frame, 3), Reply::Done));
    let fired = Event::WatchFired {
        session,
        watch: WatchId(7),
        result: Err(Errno::EIO),
    };
    assert_eq!(Event::decode(&mut driver.used(1)), Ok(fired));

    assert!(echoed(
        &mut driver.request(4, &call(session, LOSE_LATER)),
        4
    ));
    let lost = Event::Lost(Loss::Session {
        session,
        reason: Errno::ECANCELED,
    });
    assert_eq!(Event::decode(&mut driver.used(1)), Ok(lost));
}

#[test]
fn a_session_lost_while_the_event_queue_is_stopped_is_reported_once_it_runs() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    driver.stop_queue(1);
    let (first, second) = (driver.open(1), driver.open(2));
    let mut frame = driver.request(3, &call(first, LOSE));
    assert_eq!(failed(&mut frame, 3), Some(Errno::ECANCELED));
    driver.start_queue(1);
    let _features_reply_only_orders_the_channel = driver.frontend.get_features().unwrap();
    for _ in 0..2 {
        let event = driver.buffer(64);
        driver.post(1, &[(event, 64, true)]);
    }
    let mut frame = driver.request(4, &call(second, LOSE));
    assert_eq!(failed(&mut frame, 4), Some(Errno::ECANCELED));
    for session in [first, second] {
        let lost = Event::Lost(Loss::Session {
            session,
            reason: Errno::ECANCELED,
        });
        assert_eq!(Event::decode(&mut driver.used(1)), Ok(lost));
    }
}

#[test]
fn a_session_whose_executor_panics_is_lost() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let session = driver.open(1);
    let mut frame = driver.request(2, &call(session, PANIC));
    assert_eq!(failed(&mut frame, 2), Some(Errno::ECANCELED));
}

#[test]
fn sessions_complete_in_any_order() {
    let (executor, gate) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let (blocked, free) = (driver.open(1), driver.open(2));
    driver.send(3, &call(blocked, BLOCK));
    gate.entered.recv().unwrap();
    assert!(echoed(&mut driver.request(4, &call(free, ECHO)), 4));
    gate.release.send(()).unwrap();
    assert!(echoed(&mut driver.used(0), 3));
}

#[test]
fn a_close_waits_for_the_calls_before_it() {
    let (executor, gate) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let session = driver.open(1);
    driver.send(2, &call(session, BLOCK));
    driver.send(3, &call(session, ECHO));
    driver.send(4, &Request::CloseSession { session });
    gate.entered.recv().unwrap();
    gate.release.send(()).unwrap();
    assert!(echoed(&mut driver.used(0), 2));
    assert!(echoed(&mut driver.used(0), 3));
    assert!(matches!(
        reply(&mut driver.used(0), 4),
        Reply::SessionClosed
    ));
}

#[test]
fn a_call_after_a_close_fails_once_the_calls_before_the_close_are_done() {
    let (executor, gate) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let session = driver.open(1);
    driver.send(2, &call(session, BLOCK));
    driver.send(3, &Request::CloseSession { session });
    driver.send(4, &call(session, ECHO));
    gate.entered.recv().unwrap();
    gate.release.send(()).unwrap();
    assert!(echoed(&mut driver.used(0), 2));
    assert!(matches!(
        reply(&mut driver.used(0), 3),
        Reply::SessionClosed
    ));
    assert_eq!(failed(&mut driver.used(0), 4), Some(Errno::EINVAL));
}

#[test]
fn sessions_keep_ids_of_their_own_when_the_executor_repeats_its_ids() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let (first, second) = (driver.open(1), driver.open(2));
    assert_ne!(first, second);
    let mut frame = driver.request(3, &Request::CloseSession { session: first });
    assert!(matches!(reply(&mut frame, 3), Reply::SessionClosed));
    let mut frame = driver.request(4, &call(first, ECHO));
    assert_eq!(failed(&mut frame, 4), Some(Errno::EINVAL));
    assert!(echoed(&mut driver.request(5, &call(second, ECHO)), 5));
}

#[test]
fn a_request_that_does_not_decode_fails_with_id_0() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    driver.send_frame(&[0xff; 24], REPLY_LEN);
    assert_eq!(failed(&mut driver.used(0), 0), Some(Errno::EINVAL));
}

#[test]
fn a_reply_that_does_not_fit_names_its_length() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, log) = connect(executor);
    let mut hello = Vec::new();
    Request::<&[u8]>::Hello { version: 1 }
        .encode(RequestId(1), &mut hello)
        .unwrap();
    driver.send_frame(&hello, 4);
    assert_eq!(driver.used(0), Vec::<u8>::new());
    driver.send_frame(&hello, 0);
    assert_eq!(driver.used(0), Vec::<u8>::new());
    let session = driver.open(2);
    let mut too_short = Vec::new();
    Reply::<&[u8]>::TooShort { needed: 0 }
        .encode(RequestId(3), &mut too_short)
        .unwrap();
    let mut frame = Vec::new();
    call(session, ECHO)
        .encode(RequestId(3), &mut frame)
        .unwrap();
    driver.send_frame(&frame, u32::try_from(too_short.len()).unwrap());
    let mut replied = driver.used(0);
    let Reply::TooShort { needed } = reply(&mut replied, 3) else {
        panic!("the reply gives the length it needs");
    };
    driver.send_frame(&frame, needed);
    assert!(echoed(&mut driver.used(0), 3));
    let unwritten = Log::read(&log)
        .unwrap()
        .into_iter()
        .filter(|record| matches!(record.event, LogEvent::RequestFailed { .. }))
        .count();
    assert_eq!(unwritten, 2);
}

#[test]
fn a_request_for_the_default_bind_queue_of_a_vm_runs_in_the_session_set_in_the_request() {
    let (mut driver, served) = serve(gated_executor().0);
    let session = driver.open(1);
    let of_file = Request::DefaultBindQueue {
        session,
        vm: SessionVm::OfFile,
    };
    let mut frame = driver.request(2, &of_file);
    assert_eq!(
        reply(&mut frame, 2),
        Reply::DefaultBindQueue {
            queue: FILE_VM_BIND_QUEUE
        }
    );
    let created = Request::DefaultBindQueue {
        session,
        vm: SessionVm::Created(VmId::new(1).unwrap()),
    };
    let mut frame = driver.request(3, &created);
    assert_eq!(failed(&mut frame, 3), Some(Errno::ENOENT));
    let unknown = Request::DefaultBindQueue {
        session: SessionId(99),
        vm: SessionVm::OfFile,
    };
    let mut frame = driver.request(4, &unknown);
    assert_eq!(failed(&mut frame, 4), Some(Errno::EINVAL));

    drop(driver);
    served.serving.join().unwrap().unwrap();
}

mod budget {
    use std::sync::{Arc, Mutex};

    use ftlproxy_backend_test_support::identity;
    use ftlproxy_executor::{CallError, DisplayFiles, Events, Executor, Session, SessionGroup};
    use ftlproxy_wire::session::{Executed, ExportId, SessionReply, SessionRequest};
    use ftlproxy_wire::{
        Called, DeviceIdentity, Errno, Health, Reply, RequestId, SessionFile, SessionId, called_len,
    };

    use super::super::fake::ECHO;
    use super::super::{call, echoed, reply, serve};

    struct BudgetExecutor {
        budgets: Arc<Mutex<Vec<u32>>>,
    }

    struct BudgetSession {
        budgets: Arc<Mutex<Vec<u32>>>,
    }

    impl Executor for BudgetExecutor {
        fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
            Ok(identity())
        }

        fn open(
            &self,
            _: SessionGroup,
            _: Events,
            _: SessionFile,
        ) -> Result<Box<dyn Session>, Errno> {
            Ok(Box::new(BudgetSession {
                budgets: self.budgets.clone(),
            }))
        }

        fn health(&self) -> Health {
            Health::Ok
        }

        fn replies(&self) -> bool {
            true
        }

        fn release_export(&self, _: ExportId) -> Result<(), Errno> {
            Ok(())
        }

        fn display_files(&self) -> Option<&dyn DisplayFiles> {
            None
        }
    }

    impl Session for BudgetSession {
        fn id(&self) -> SessionId {
            SessionId(1)
        }

        fn run(
            &mut self,
            request: SessionRequest<&[u8]>,
        ) -> Result<SessionReply<Vec<u8>>, CallError> {
            let SessionRequest::Call {
                args,
                max_return_segments,
                ..
            } = request
            else {
                return Err(Errno::EINVAL.into());
            };
            self.budgets.lock().unwrap().push(max_return_segments);
            Ok(SessionReply::Executed(Executed {
                called: Called {
                    result: Ok(Vec::new()),
                    args: args.to_vec(),
                },
                fence: None,
                banned_queue: None,
            }))
        }

        fn drain_binds(&mut self) -> Result<(), CallError> {
            Ok(())
        }
    }

    #[test]
    fn call_reply_room_is_enforced_and_forwarded_as_segment_budget() {
        let budgets = Arc::new(Mutex::new(Vec::new()));
        let (mut driver, served) = serve(BudgetExecutor {
            budgets: budgets.clone(),
        });
        let session = driver.open(1);

        let mut frame = Vec::new();
        call(session, ECHO)
            .encode(RequestId(2), &mut frame)
            .unwrap();
        let min_reply = u32::try_from(called_len(8, 0)).unwrap();

        driver.send_frame(&frame, min_reply - 1);
        let mut short = driver.used(0);
        assert_eq!(
            reply(&mut short, 2),
            Reply::TooShort { needed: min_reply },
            "a call whose reply buffer cannot hold the Executed header is refused before execution"
        );
        assert_eq!(*budgets.lock().unwrap(), Vec::<u32>::new());

        let extra = 96u32;
        driver.send_frame(&frame, min_reply + extra);
        assert!(echoed(&mut driver.used(0), 2));
        assert_eq!(*budgets.lock().unwrap(), [extra]);

        drop(driver);
        served.serving.join().unwrap().unwrap();
    }
}
