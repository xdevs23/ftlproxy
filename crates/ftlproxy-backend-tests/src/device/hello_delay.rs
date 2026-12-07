// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_backend_hello_delay::HelloDelay;
use ftlproxy_backend_test_support::NoIoctls;
use ftlproxy_wire::{Reply, Request, RequestId};

use super::driver::Driver;
use super::fake::gated_executor;
use super::{Served, identity_of, reply, serve_with};

fn delayed() -> (Driver, Served, Arc<HelloDelay>) {
    let (executor, _) = gated_executor();
    let delay = Arc::new(HelloDelay::default());
    let (driver, served) = serve_with(executor, NoIoctls, None, delay.clone());
    (driver, served, delay)
}

#[test]
fn a_held_hello_is_answered_once_released() {
    let (mut driver, _served, delay) = delayed();
    driver.send(1, &Request::Hello { version: 1 });
    driver.open_unused_session(2);
    delay.release();
    assert!(identity_of(&mut driver.used(0), 1));
    driver.send(3, &Request::Hello { version: 1 });
    driver.open_unused_session(4);
}

#[test]
fn a_release_before_hello_answers_the_next_one() {
    let (mut driver, _served, delay) = delayed();
    delay.release();
    assert!(identity_of(
        &mut driver.request(1, &Request::Hello { version: 1 }),
        1
    ));
    driver.send(2, &Request::Hello { version: 1 });
    driver.open_unused_session(3);
    delay.release();
    assert!(identity_of(&mut driver.used(0), 2));
}

#[test]
fn a_hello_too_short_for_the_identity_does_not_use_the_release() {
    let (mut driver, _served, delay) = delayed();
    let mut hello = Vec::new();
    Request::<&[u8]>::Hello { version: 1 }
        .encode(RequestId(1), &mut hello)
        .unwrap();
    let mut too_short = Vec::new();
    Reply::<&[u8]>::TooShort { needed: 0 }
        .encode(RequestId(1), &mut too_short)
        .unwrap();
    driver.send_frame(&hello, u32::try_from(too_short.len()).unwrap());
    driver.open_unused_session(2);
    delay.release();
    let mut replied = driver.used(0);
    let Reply::TooShort { needed } = reply(&mut replied, 1) else {
        panic!("the reply gives the length it needs");
    };
    driver.send_frame(&hello, needed);
    assert!(identity_of(&mut driver.used(0), 1));
    driver.send(3, &Request::Hello { version: 1 });
    driver.open_unused_session(4);
}

#[test]
fn a_hello_held_until_the_device_starts_again_is_dropped() {
    let (mut driver, _served, delay) = delayed();
    driver.send(1, &Request::Hello { version: 1 });
    driver.open_unused_session(2);
    driver.stop();
    driver.restart();
    delay.release();
    assert!(identity_of(
        &mut driver.request(4, &Request::Hello { version: 1 }),
        4
    ));
}
