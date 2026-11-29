// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec;
use alloc::vec::Vec;
use core::mem::offset_of;

use super::ChangeHead;
use crate::session;
use crate::tests::object;
use crate::{HEADER_LEN, RequestId, WireError};

#[test]
fn joined_changes_grow_the_last_change_by_the_bytes_that_follow_it() {
    let mut joined = session::JoinedChanges::default();
    joined.push(object(2), 64, 2).unwrap().fill(1);
    joined.push(object(2), 66, 1).unwrap().fill(2);
    joined.push(object(3), 67, 1).unwrap().fill(3);
    joined.push(object(3), 69, 1).unwrap().fill(4);
    joined.close_last();
    joined.push(object(3), 70, 1).unwrap().fill(5);
    let list = joined.into_list();
    let changes: Vec<(u32, u64, Vec<u8>)> = session::Changes::new(&list)
        .map(|change| {
            let change = change.unwrap();
            (change.object.get(), change.offset, change.bytes.to_vec())
        })
        .collect();
    let expected = [
        (2, 64, vec![1, 1, 2]),
        (3, 67, vec![3]),
        (3, 69, vec![4]),
        (3, 70, vec![5]),
    ];
    assert_eq!(changes, expected);
}

#[test]
fn changes_come_back_in_order() {
    let mut list = Vec::new();
    session::push_change(&mut list, object(2), 64, 3)
        .unwrap()
        .copy_from_slice(&[1, 2, 3]);
    session::push_change(&mut list, object(7), 4096, 1)
        .unwrap()
        .copy_from_slice(&[9]);
    let changes: Vec<(u32, u64, Vec<u8>)> = session::Changes::new(&list)
        .map(|change| {
            change.map(|change| (change.object.get(), change.offset, change.bytes.to_vec()))
        })
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(changes, [(2, 64, vec![1, 2, 3]), (7, 4096, vec![9])]);
    let first = session::Change {
        object: object(2),
        offset: 64,
        bytes: &[1, 2, 3],
    };
    let cut = &list[..list.len() - 1];
    let read: Vec<_> = session::Changes::new(cut).collect();
    assert_eq!(read, [Ok(first), Err(WireError::Truncated)]);
    let mut no_object = list.clone();
    no_object[offset_of!(ChangeHead, object)] = 0;
    let read: Vec<_> = session::Changes::new(&no_object).collect();
    assert_eq!(
        read,
        [Err(WireError::Malformed)],
        "the first error ends the list"
    );
}

#[test]
fn a_write_whose_list_does_not_decode_does_not_decode() {
    let mut list = session::ChangeList::<Vec<u8>>::new();
    list.push(object(2), 64, &[1, 2, 3]).unwrap();
    let write = session::SessionRequest::Write(list.shared());
    let mut frame = Vec::new();
    write.encode(RequestId(1), &mut frame).unwrap();
    let mut no_object = frame.clone();
    no_object[HEADER_LEN + offset_of!(ChangeHead, object)] = 0;
    let decoded = session::SessionRequest::decode(&mut no_object);
    assert_eq!(decoded.err(), Some(WireError::Malformed));
    let mut longer = frame.clone();
    longer[HEADER_LEN + offset_of!(ChangeHead, len)] = 4;
    let decoded = session::SessionRequest::decode(&mut longer);
    assert_eq!(decoded.err(), Some(WireError::Truncated));
}
