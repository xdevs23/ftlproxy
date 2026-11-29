// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::session::{self, Watch};
use crate::tests::queue_watch;
use crate::{RequestId, WireError};

#[test]
fn a_watched_value_fits_where_the_object_has_its_eight_bytes_at_a_multiple_of_eight() {
    assert!(Watch::fits(0, 8));
    assert!(Watch::fits(0x1ff8, 0x2000), "the last 8 bytes");
    assert!(!Watch::fits(0x1ffc, 0x2000), "4 bytes beyond the end");
    assert!(!Watch::fits(0x2000, 0x2000), "one byte past the end");
    assert!(!Watch::fits(0x1004, 0x2000), "not a multiple of 8");
    assert!(!Watch::fits(u64::MAX - 7, u64::MAX), "beyond 64 bits");
}

#[test]
fn a_watch_of_a_queue_names_a_queue() {
    let mut frame = Vec::new();
    let watch = session::SessionRequest::<&[u8]>::WatchQueue(queue_watch());
    watch.encode(RequestId(1), &mut frame).unwrap();
    let queue = frame.len() - size_of::<u32>();
    frame[queue..].fill(0);
    let decoded = session::SessionRequest::decode(&mut frame);
    assert_eq!(decoded.err(), Some(WireError::Malformed));
}
