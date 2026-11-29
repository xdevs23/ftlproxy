// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::segment::{self, Segments};
use crate::tests::{Limited, assert_same};
use crate::{OutOfMemory, WireError};

#[test]
fn segments_come_back_in_order() {
    let mut list = Vec::new();
    segment::push(&mut list, 3)
        .unwrap()
        .copy_from_slice(&[1, 2, 3]);
    let _empty = segment::push(&mut list, 0).unwrap();
    segment::push(&mut list, 1).unwrap()[0] = 4;
    assert_eq!(list.len(), [3, 0, 1].map(segment::encoded_len).iter().sum());

    let segments: Result<Vec<&mut [u8]>, _> = Segments::new(&mut list).collect();
    let expected: [&[u8]; 3] = [&[1, 2, 3], &[], &[4]];
    assert_same(segments.unwrap(), expected);
}

#[test]
fn a_cut_segment_list_fails() {
    let mut list = Vec::new();
    let _unfilled = segment::push(&mut list, 3).unwrap();
    list.truncate(list.len() - 1);
    let mut segments = Segments::new(&mut list);
    assert_eq!(segments.next(), Some(Err(WireError::Truncated)));
}

#[test]
fn a_segment_that_the_list_has_no_room_for_fails() {
    for room in [3, 6] {
        let mut list = Limited::new(room);
        assert_eq!(segment::push(&mut list, 3), Err(OutOfMemory));
    }
    let mut list = Limited::new(segment::encoded_len(3));
    assert_eq!(segment::push(&mut list, 3).unwrap(), [0, 0, 0]);
}
