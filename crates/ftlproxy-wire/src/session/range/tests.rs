// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::session;
use crate::tests::object;
use crate::{HEADER_LEN, RequestId, WireError};

#[test]
fn a_read_of_changes_whose_list_does_not_decode_does_not_decode() {
    let mut ranges = session::RangeList::<Vec<u8>>::new();
    let range = session::Range {
        object: object(2),
        offset: 0,
        len: 64,
    };
    ranges.push(range).unwrap();
    let read = session::SessionRequest::ReadChanged(ranges.shared());
    let mut frame = Vec::new();
    read.encode(RequestId(1), &mut frame).unwrap();
    let mut no_object = frame.clone();
    no_object[HEADER_LEN] = 0;
    let decoded = session::SessionRequest::decode(&mut no_object);
    assert_eq!(decoded.err(), Some(WireError::Malformed));
    let mut cut = frame.clone();
    cut.truncate(cut.len() - 1);
    cut[2 * size_of::<u16>()] -= 1;
    let decoded = session::SessionRequest::decode(&mut cut);
    assert_eq!(decoded.err(), Some(WireError::Truncated));
}

#[test]
fn the_changes_of_a_range_take_at_most_its_bound() {
    let range = session::Range {
        object: object(1),
        offset: 60,
        len: 1000,
    };
    let block = session::CHANGE_BLOCK as u64;
    let end = range.offset + u64::from(range.len);
    let mut list = Vec::new();
    let mut at = range.offset;
    while at < end {
        let next = (at / block + 1) * block;
        let len = u32::try_from(next.min(end) - at).unwrap();
        let _bytes_unchecked = session::push_change(&mut list, range.object, at, len).unwrap();
        at = next + block;
    }
    assert!(list.len() as u64 <= range.changes_bound());
}
