// SPDX-License-Identifier: GPL-3.0-only

use vhost_user_backend::VringT;

use crate::bench::Bench;

#[test]
fn a_kick_for_a_stopped_queue_is_not_an_error() {
    Bench::new().kick();
}

#[test]
fn a_start_on_rings_elsewhere_is_a_reset() {
    let bench = Bench::new();
    bench.start_both(0);
    bench.kick();
    bench.stop();
    bench.start(0, 0x4000);
    bench.start(1, 0x2000);
    bench.kick();
    assert_eq!(bench.generation(), 1);
}

#[test]
fn a_second_stop_before_the_device_settled_the_start_keeps_the_first() {
    let bench = Bench::new();
    bench.start_both(0);
    bench.kick();
    bench.stop();
    bench.start_both(0x4000);
    bench.stop();
    bench.start_both(0x4000);
    bench.kick();
    assert_eq!(bench.generation(), 1, "the queues last ran on other rings");
}

#[test]
fn a_queue_enabled_without_rings_after_a_stop_is_a_reset() {
    let bench = Bench::new();
    bench.start_both(0);
    bench.kick();
    bench.stop();
    bench.start(0, 0);
    bench.vrings[1].set_enabled(true);
    bench.kick();
    assert_eq!(bench.generation(), 1);
    assert!(
        bench.vrings[0].running().is_some(),
        "the request queue runs"
    );
}
