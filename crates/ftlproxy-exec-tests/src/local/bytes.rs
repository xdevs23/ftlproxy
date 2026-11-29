// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_executor::Session;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{
    ChangeList, Changes, ObjectId, Range, RangeList, SessionReply, SessionRequest,
};

use super::{LocalSession, SIZE, call, create, no_extensions, session};
use crate::fake::FIRST_HANDLE;

pub(super) fn read(
    session: &mut LocalSession,
    object: u32,
    offset: u64,
    len: u32,
) -> Result<Vec<u8>, Errno> {
    match session.run(SessionRequest::Read(Range {
        object: ObjectId::new(object).unwrap(),
        offset,
        len,
    })) {
        Ok(SessionReply::Bytes(bytes)) => Ok(bytes),
        other => Err(other.err().map_or(Errno::EIO, |error| error.errno())),
    }
}

pub(super) fn write(
    session: &mut LocalSession,
    object: u32,
    offset: u64,
    bytes: &[u8],
) -> Result<(), Errno> {
    write_changes(session, &[(object, offset, bytes)])
}

pub(super) fn write_changes(
    session: &mut LocalSession,
    changes: &[(u32, u64, &[u8])],
) -> Result<(), Errno> {
    let mut list = ChangeList::<Vec<u8>>::new();
    for (object, offset, bytes) in changes {
        list.push(ObjectId::new(*object).unwrap(), *offset, bytes)
            .unwrap();
    }
    let write = SessionRequest::Write(list.shared());
    let reply = session.run(write).map_err(|error| error.errno())?;
    assert_eq!(reply, SessionReply::Done);
    Ok(())
}

#[test]
fn object_bytes_are_read_and_written_within_the_object() {
    let (_, mut session) = session();
    let object = create(&mut session);
    write(&mut session, object, 4090, &[1, 2, 3]).unwrap();
    assert_eq!(
        read(&mut session, object, 4089, 7),
        Ok(vec![0, 1, 2, 3, 0, 0, 0])
    );
    assert_eq!(read(&mut session, object, 4090, 7), Err(Errno::EINVAL));
    assert_eq!(
        write(&mut session, object, u64::MAX, &[1]),
        Err(Errno::EINVAL)
    );
    assert_eq!(read(&mut session, object + 1, 0, 1), Err(Errno::ENOENT));
}

#[test]
fn a_write_of_several_changes_writes_all_of_them_or_none() {
    let (_, mut session) = session();
    let (first, second) = (create(&mut session), create(&mut session));
    let changes = [
        (first, 8, &[1, 2][..]),
        (second, 8, &[3]),
        (first, 100, &[4]),
    ];
    write_changes(&mut session, &changes).unwrap();
    assert_eq!(read(&mut session, first, 8, 2), Ok(vec![1, 2]));
    assert_eq!(read(&mut session, second, 8, 1), Ok(vec![3]));
    assert_eq!(read(&mut session, first, 100, 1), Ok(vec![4]));
    let outside = [(first, 0, &[9][..]), (first, u64::from(SIZE), &[9])];
    assert_eq!(write_changes(&mut session, &outside), Err(Errno::EINVAL));
    let overlapping = [(first, 0, &[9, 9][..]), (second, 0, &[9]), (first, 1, &[9])];
    assert_eq!(
        write_changes(&mut session, &overlapping),
        Err(Errno::EINVAL)
    );
    let unknown = [(first, 0, &[9][..]), (second + 1, 0, &[9])];
    assert_eq!(write_changes(&mut session, &unknown), Err(Errno::ENOENT));
    assert_eq!(
        (
            read(&mut session, first, 0, 2),
            read(&mut session, second, 0, 1)
        ),
        (Ok(vec![0, 0]), Ok(vec![0])),
        "nothing of a write that fails"
    );
}

fn whole(object: u32) -> Range {
    Range {
        object: ObjectId::new(object).unwrap(),
        offset: 0,
        len: SIZE,
    }
}

fn changes(session: &mut LocalSession, object: u32) -> Vec<(u64, Vec<u8>)> {
    changes_in(session, &[whole(object)])
        .into_iter()
        .map(|(_, at, bytes)| (at, bytes))
        .collect()
}

pub(super) fn changes_in(session: &mut LocalSession, ranges: &[Range]) -> Vec<(u32, u64, Vec<u8>)> {
    let changed = read_changed(session, ranges).expect("the read of changes fails");
    Changes::new(&changed)
        .map(|change| {
            change.map(|change| (change.object.get(), change.offset, change.bytes.to_vec()))
        })
        .collect::<Result<_, _>>()
        .unwrap()
}

pub(super) fn read_changed(session: &mut LocalSession, ranges: &[Range]) -> Result<Vec<u8>, Errno> {
    let mut list = RangeList::<Vec<u8>>::new();
    for range in ranges {
        list.push(*range).unwrap();
    }
    match session.run(SessionRequest::ReadChanged(list.shared())) {
        Ok(SessionReply::Changes(changed)) => Ok(changed),
        other => Err(other.err().map_or(Errno::EIO, |error| error.errno())),
    }
}

#[test]
fn only_the_blocks_that_changed_come_back_and_each_once() {
    let (node, mut session) = session();
    let object = create(&mut session);
    assert_eq!(changes(&mut session, object), []);
    {
        let mut state = node.state();
        let bytes = state.objects.get_mut(&FIRST_HANDLE).unwrap();
        (bytes[70], bytes[130], bytes[4095]) = (1, 2, 3);
    }
    let changed = changes(&mut session, object);
    let ranges: Vec<(u64, usize)> = changed
        .iter()
        .map(|(at, bytes)| (at.to_owned(), bytes.len()))
        .collect();
    assert_eq!(ranges, [(64, 128), (4032, 64)], "two runs of whole blocks");
    assert_eq!(
        (changed[0].1[6], changed[0].1[66], changed[1].1[63]),
        (1, 2, 3)
    );
    assert_eq!(
        changes(&mut session, object),
        [],
        "a change comes back once"
    );
    write(&mut session, object, 0, &[9; 8]).unwrap();
    assert_eq!(
        changes(&mut session, object),
        [],
        "what the executor wrote is known"
    );
}

#[test]
fn what_the_executor_wrote_is_known_before_the_first_read_of_changes() {
    let (node, mut session) = session();
    let object = create(&mut session);
    write(&mut session, object, 60, &[9; 8]).unwrap();
    assert_eq!(changes(&mut session, object), []);
    node.state().objects.get_mut(&FIRST_HANDLE).unwrap()[105] = 7;
    let range = Range {
        object: ObjectId::new(object).unwrap(),
        offset: 100,
        len: 10,
    };
    assert_eq!(
        changes_in(&mut session, &[range]),
        [(object, 100, vec![0, 0, 0, 0, 0, 7, 0, 0, 0, 0])],
        "a change covers the part of its block within the range"
    );
}

#[test]
fn one_read_of_changes_reports_its_ranges_in_order_or_fails_before_any() {
    let (node, mut session) = session();
    let (first, second) = (create(&mut session), create(&mut session));
    {
        let mut state = node.state();
        state.objects.get_mut(&FIRST_HANDLE).unwrap()[10] = 1;
        state.objects.get_mut(&(FIRST_HANDLE + 1)).unwrap()[200] = 2;
    }
    let outside = Range {
        offset: 1,
        ..whole(first)
    };
    let unknown = whole(second + 1);
    let overlapping = Range {
        offset: 4000,
        len: 96,
        ..whole(first)
    };
    let failing = [
        (outside, Errno::EINVAL),
        (unknown, Errno::ENOENT),
        (overlapping, Errno::EINVAL),
    ];
    for (failing, errno) in failing {
        let ranges = [whole(second), whole(first), failing];
        assert_eq!(read_changed(&mut session, &ranges), Err(errno));
    }
    let changed = changes_in(&mut session, &[whole(second), whole(first)]);
    let found: Vec<(u32, u64)> = changed
        .iter()
        .map(|(object, at, _)| (*object, *at))
        .collect();
    assert_eq!(
        found,
        [(second, 192), (first, 0)],
        "the changes of a failed read stay unreported"
    );
}

#[test]
fn the_changes_of_a_range_join_across_batches_and_those_of_two_ranges_do_not() {
    let (node, mut session) = session();
    let batch = ftlproxy_executor::TRANSFER_LEN;
    let size = 2 * batch;
    let create = DrmXeGemCreate {
        size: size as u64,
        placement: 1,
        cpu_caching: 1,
        ..Default::default()
    };
    let object = call(
        &mut session,
        DRM_IOCTL_XE_GEM_CREATE,
        &create,
        &no_extensions(),
    )
    .unwrap()
    .handle;
    let changed = batch - 64..batch + 64;
    node.state().objects.get_mut(&FIRST_HANDLE).unwrap()[changed.clone()].fill(7);
    let range = |offset: usize, len: usize| Range {
        object: ObjectId::new(object).unwrap(),
        offset: offset as u64,
        len: u32::try_from(len).unwrap(),
    };
    let at = changed.start as u64;
    assert_eq!(
        changes_in(&mut session, &[range(0, size)]),
        [(object, at, vec![7; 128])],
        "one change across the batches"
    );
    node.state().objects.get_mut(&FIRST_HANDLE).unwrap()[changed].fill(8);
    let halves = [range(0, batch), range(batch, batch)];
    assert_eq!(
        changes_in(&mut session, &halves),
        [(object, at, vec![8; 64]), (object, at + 64, vec![8; 64])],
        "a change of each range"
    );
    assert_eq!(read(&mut session, object, at, 128), Ok(vec![8; 128]));
}
