// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec::Vec;

use ftlproxy_uapi::drm::{_IOC_NRSHIFT, _IOC_SIZESHIFT};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use ftlproxy_core::walk::{Fit, Ioctl, Report, Visitor, Walk, WalkError};

use crate::{Counterpart, LengthsOverflow, Reported, walk_each};

const TOY_SIZE: u32 = 16;
const _: () = assert!(size_of::<Toy>() == TOY_SIZE as usize);

const TOY_CMD: u32 = (0x40 << _IOC_NRSHIFT) | (TOY_SIZE << _IOC_SIZESHIFT);

#[derive(FromBytes, IntoBytes, Immutable, Default)]
#[repr(C)]
struct Toy {
    count: u32,
    handle: u32,
    data: u64,
}

#[test]
fn a_counterpart_receives_fields_at_their_offsets() {
    let toy = Toy {
        count: 2,
        data: 0x1000,
        ..Default::default()
    };
    let mut other = Toy {
        count: 9,
        data: 9,
        handle: 9,
    };
    let mut counterpart = Counterpart::new(other.as_mut_bytes());
    counterpart.place(&toy);
    counterpart.copy(&toy.data).unwrap();
    assert_eq!(counterpart.get(&toy.handle), Some(9));
    let other = Toy::read_from_bytes(counterpart.bytes()).unwrap();
    assert_eq!((other.count, other.data, other.handle), (9, 0x1000, 9));
}

#[test]
fn a_held_span_in_a_counterpart_blocks_overlapping_copies_and_keeps_set_unconditional() {
    let src = [0x11u8; 16];
    let mut dst = [0xAAu8; 16];
    let mut counterpart = Counterpart::new(&mut dst);
    counterpart.place(&src);
    let mid: &[u8; 4] = src[4..8].try_into().unwrap();
    counterpart.hold(mid).unwrap();
    assert_eq!(counterpart.hold(mid), None, "a second hold fails");

    let full: &[u8; 4] = src[4..8].try_into().unwrap();
    counterpart.copy(full).unwrap();
    assert_eq!(counterpart.bytes(), &[0xAA; 16]);

    let left_overlap: &[u8; 4] = src[2..6].try_into().unwrap();
    counterpart.copy(left_overlap).unwrap();
    assert_eq!(
        &counterpart.bytes()[..8],
        &[0xAA, 0xAA, 0x11, 0x11, 0xAA, 0xAA, 0xAA, 0xAA]
    );

    let right_overlap: &[u8; 4] = src[6..10].try_into().unwrap();
    counterpart.copy(right_overlap).unwrap();
    assert_eq!(
        &counterpart.bytes()[4..12],
        &[0xAA, 0xAA, 0xAA, 0xAA, 0x11, 0x11, 0xAA, 0xAA]
    );

    let before: &[u8; 2] = src[0..2].try_into().unwrap();
    let after: &[u8; 2] = src[14..16].try_into().unwrap();
    counterpart.copy(before).unwrap();
    counterpart.copy(after).unwrap();
    assert_eq!(&counterpart.bytes()[0..2], &[0x11, 0x11]);
    assert_eq!(&counterpart.bytes()[14..16], &[0x11, 0x11]);

    let spanning: &[u8; 12] = src[2..14].try_into().unwrap();
    counterpart.copy(spanning).unwrap();
    assert_eq!(&counterpart.bytes()[4..8], &[0xAA, 0xAA, 0xAA, 0xAA]);
    assert_eq!(&counterpart.bytes()[8..14], &[0x11; 6]);

    counterpart.set(4, &0x4433_2211u32).unwrap();
    assert_eq!(&counterpart.bytes()[4..8], &[0x11, 0x22, 0x33, 0x44]);
}

#[test]
fn holding_outside_a_counterpart_fails() {
    let src = [0u8; 16];
    let mut dst = [0u8; 8];
    let mut counterpart = Counterpart::new(&mut dst);
    counterpart.place(&src);
    let tail: &[u8; 8] = src[8..16].try_into().unwrap();
    assert_eq!(counterpart.hold(tail), None);
}

struct ReportedToyWalk;

impl Walk for ReportedToyWalk {
    type Struct = Toy;

    fn walk<V: Visitor>(s: &mut Toy, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.handle)?;
        v.reported_out(&mut s.data, &mut s.count, Report::bytes(Fit::Exact))
    }
}

struct AtMostToyWalk;

impl Walk for AtMostToyWalk {
    type Struct = Toy;

    fn walk<V: Visitor>(s: &mut Toy, v: &mut V) -> Result<(), V::Error> {
        v.reported_out(
            &mut s.data,
            &mut s.count,
            Report::elements::<u64>(Fit::AtMost),
        )
    }
}

fn toy_bytes(count: u32) -> Vec<u8> {
    Toy {
        count,
        ..Toy::default()
    }
    .as_bytes()
    .to_vec()
}

fn lengths(ioctl: &Ioctl<Reported>, count: u32, mut reported: Reported) -> (Reported, Toy) {
    let mut args = toy_bytes(count);
    ioctl.walk(&mut args, &mut reported).unwrap();
    (reported, Toy::read_from_bytes(&args).unwrap())
}

#[test]
fn asking_for_reported_lengths_clears_them_and_reading_keeps_them() {
    let ioctl = Ioctl::<Reported>::new::<ReportedToyWalk, TOY_CMD>();
    let (ask, asking) = lengths(&ioctl, 2, Reported::ask());
    assert!(ask.claims());
    assert_eq!(asking.count, 0);
    let (read, read_toy) = lengths(&ioctl, 2, Reported::read());
    assert_eq!(read_toy.count, 2);
    assert!(!lengths(&ioctl, 0, Reported::read()).0.claims());

    assert!(read.admits(&ask));
    assert!(!read.admits(&lengths(&ioctl, 1, Reported::read()).0));
}

#[test]
fn a_length_at_most_the_reported_one_fits_below_it() {
    let ioctl = Ioctl::<Reported>::new::<AtMostToyWalk, TOY_CMD>();
    let reported = lengths(&ioctl, 3, Reported::read()).0;
    for (claimed, admitted) in [(1, true), (3, true), (4, false)] {
        let claimed = lengths(&ioctl, claimed, Reported::read()).0;
        assert_eq!(reported.admits(&claimed), admitted);
    }
}

#[test]
fn each_struct_of_an_array_is_walked_and_stored_back() {
    let mut bytes = [toy_bytes(2), toy_bytes(3)].concat();
    let mut ask = Reported::ask();
    walk_each::<ReportedToyWalk, _>(&mut bytes, &mut ask).unwrap();
    assert_eq!(ask.exact, 5);
    let toys: Vec<Toy> = bytes
        .chunks(size_of::<Toy>())
        .map(|toy| Toy::read_from_bytes(toy).unwrap())
        .collect();
    assert!(toys.iter().all(|toy| toy.count == 0));

    bytes.truncate(bytes.len() - 1);
    assert!(matches!(
        walk_each::<ReportedToyWalk, _>(&mut bytes, &mut Reported::ask()),
        Err(WalkError::Size { .. })
    ));
}

#[test]
fn reported_lengths_past_64_bits_fail() {
    let ioctl = Ioctl::<Reported>::new::<ReportedToyWalk, TOY_CMD>();
    let mut read = Reported::read();
    (read.exact, read.at_most) = (u64::MAX - 1, u64::MAX - 1);
    let failed = ioctl.walk(&mut toy_bytes(2), &mut read).unwrap_err();
    assert!(
        matches!(failed, WalkError::Visitor(rule) if rule.downcast::<LengthsOverflow>().is_some())
    );
}
