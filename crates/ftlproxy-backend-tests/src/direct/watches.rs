// SPDX-License-Identifier: GPL-3.0-only

use super::RAM;
use super::recording_session::RecordedRequest;
use super::setup::{Setup, run};

#[test]
fn a_watch_uses_the_actual_guest_page() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM + 0x3000, 1)]);
    setup.watch(object, 8).unwrap();
    assert_eq!(setup.seen(), [RecordedRequest::MemoryWatch(0x3008)]);
}
