// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_wire::{Errno, Event, Loss, Reply, Request, SessionFile};

use super::fake::{BLOCK, ECHO, LOSE, gated_executor};
use super::{call, connect, echoed, failed, identity_of, reply, serve};

#[test]
fn a_reset_ends_the_sessions_and_drops_their_replies() {
    let (executor, gate) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let session = driver.open(1);
    driver.send(2, &call(session, BLOCK));
    driver.send(3, &call(session, ECHO));
    gate.entered.recv().unwrap();
    driver.stop();
    gate.release.send(()).unwrap();
    driver.reset();
    assert_eq!(driver.used_count(0), 1, "only the open completed");
    driver.start_queues();
    let mut frame = driver.request(4, &call(session, ECHO));
    assert_eq!(failed(&mut frame, 4), Some(Errno::EINVAL));
    assert_ne!(driver.open(5), session);
}

#[test]
fn a_start_on_new_rings_ends_the_sessions_and_drops_their_replies() {
    let (executor, gate) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let session = driver.open(1);
    driver.send(2, &call(session, BLOCK));
    gate.entered.recv().unwrap();
    driver.stop();
    gate.release.send(()).unwrap();
    driver.restart();
    assert_eq!(driver.used_count(0), 0, "the new rings are empty");
    let mut frame = driver.request(3, &call(session, ECHO));
    assert_eq!(failed(&mut frame, 3), Some(Errno::EINVAL));
    assert_ne!(driver.open(4), session);
}

#[test]
fn a_stop_and_continue_keeps_the_sessions_and_replies_to_the_calls_in_flight() {
    let (executor, gate) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let (session, other) = (driver.open(1), driver.open(2));
    driver.send(3, &call(session, BLOCK));
    driver.send(4, &call(session, BLOCK));
    gate.entered.recv().unwrap();
    assert!(echoed(&mut driver.request(5, &call(other, ECHO)), 5));
    driver.stop();
    gate.release.send(()).unwrap();
    gate.entered.recv().unwrap();
    assert_eq!(
        driver.used_count(0),
        3,
        "no reply is written to the stopped rings"
    );
    driver.resume();
    assert!(echoed(&mut driver.used(0), 3));
    gate.release.send(()).unwrap();
    assert!(echoed(&mut driver.used(0), 4));
    assert!(echoed(&mut driver.request(6, &call(session, ECHO)), 6));
    assert_eq!(driver.used_count(0), 6, "each request has one reply");
}

#[test]
fn a_request_posted_while_the_device_is_stopped_runs_once_it_continues() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let session = driver.open(1);
    driver.stop();
    driver.send(2, &call(session, ECHO));
    let _kicks_withheld_from_stopped_device = driver.queues[0].kick.read().unwrap();
    driver.resume();
    assert!(echoed(&mut driver.used(0), 2));
}

#[test]
fn a_session_on_a_file_that_the_vendor_does_not_have_is_refused() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let request = Request::OpenSession {
        file: SessionFile::Character(0),
    };
    assert_eq!(
        failed(&mut driver.request(1, &request), 1),
        Some(Errno::ENODEV)
    );
    let session = driver.open(2);
    assert!(echoed(&mut driver.request(3, &call(session, ECHO)), 3));
}

#[test]
fn a_hello_ends_the_sessions_of_the_driver_before() {
    let (executor, _) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let session = driver.open(1);
    driver.send(2, &Request::Hello { version: 1 });
    driver.send(
        3,
        &Request::OpenSession {
            file: SessionFile::Render,
        },
    );
    assert!(identity_of(&mut driver.used(0), 2));
    let mut frame = driver.used(0);
    let Reply::SessionOpened { session: opened } = reply(&mut frame, 3) else {
        panic!("a session opens right after the Hello");
    };
    assert_ne!(opened, session);
    let mut frame = driver.request(4, &call(session, ECHO));
    assert_eq!(failed(&mut frame, 4), Some(Errno::EINVAL));
    assert!(echoed(&mut driver.request(5, &call(opened, ECHO)), 5));
}

#[test]
fn the_events_of_a_stop_go_out_once_the_queues_continue() {
    let (executor, gate) = gated_executor();
    let (mut driver, _dir, _) = connect(executor);
    let event = driver.buffer(64);
    driver.post(1, &[(event, 64, true)]);
    let (session, other) = (driver.open(1), driver.open(2));
    driver.send(3, &call(session, BLOCK));
    driver.send(4, &call(session, LOSE));
    gate.entered.recv().unwrap();
    assert!(echoed(&mut driver.request(5, &call(other, ECHO)), 5));
    driver.stop();
    gate.release.send(()).unwrap();
    driver.resume();
    assert!(echoed(&mut driver.used(0), 3));
    assert_eq!(failed(&mut driver.used(0), 4), Some(Errno::ECANCELED));
    let lost = Event::Lost(Loss::Session {
        session,
        reason: Errno::ECANCELED,
    });
    assert_eq!(Event::decode(&mut driver.used(1)), Ok(lost));
}

#[test]
fn serving_ends_when_the_frontend_disconnects() {
    let (executor, _) = gated_executor();
    let (mut driver, served) = serve(executor);
    let session = driver.open(1);
    assert!(echoed(&mut driver.request(2, &call(session, ECHO)), 2));
    drop(driver);
    served.serving.join().unwrap().unwrap();
}
