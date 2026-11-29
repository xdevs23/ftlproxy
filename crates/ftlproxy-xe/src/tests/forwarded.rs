// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::walk::Registry;

use super::Recorder;
use crate::Xe;
use crate::guest::FORWARDED;

#[test]
fn every_ioctl_that_the_guest_forwards_has_a_walk() {
    for &nr in FORWARDED {
        assert!(Xe.ioctl::<Recorder>(nr).is_some(), "{nr:#x}");
    }
}
