// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use core::any::TypeId;
use std::vec::Vec;

use ftlproxy_uapi::drm::{_IOC_NRSHIFT, _IOC_SIZEMASK, _IOC_SIZESHIFT};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::super::recorder::{Recorder, Seen};
use super::super::{PayloadWalk, Rule};
use super::*;

const TOY_SIZE: u32 = 24;
const _: () = assert!(size_of::<Toy>() == TOY_SIZE as usize);

const TOY_CMD: u32 = (0x40 << _IOC_NRSHIFT) | (TOY_SIZE << _IOC_SIZESHIFT);

#[derive(FromBytes, IntoBytes, Immutable, Default)]
#[repr(C)]
struct Inner {
    value: u32,
}

#[derive(FromBytes, IntoBytes, Immutable, Default)]
#[repr(C)]
struct Toy {
    count: u32,
    inner: Inner,
    data: u64,
    handle: u32,
    pad: u32,
}

struct InnerWalk;

impl Walk for InnerWalk {
    type Struct = Inner;

    fn walk<V: Visitor>(s: &mut Inner, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.value)
    }
}

struct ToyWalk;

impl Walk for ToyWalk {
    type Struct = Toy;

    fn walk<V: Visitor>(s: &mut Toy, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.count)?;
        v.inline::<InnerWalk>(&mut s.inner)?;
        v.blob(&mut s.data, s.count, Dir::Out)?;
        v.scalar(&mut s.handle)?;
        v.reserved(&s.pad)
    }

    fn selector(s: &Toy) -> Option<u32> {
        Some(s.handle)
    }
}

#[derive(Debug)]
struct PayloadStartsWithFf;

impl Rule for PayloadStartsWithFf {}

impl PayloadWalk for ToyWalk {
    fn check_payload(_: &Toy, payload: &[u8]) -> Result<(), &'static dyn Rule> {
        match payload.first() {
            Some(0xff) => Err(&PayloadStartsWithFf),
            _ => Ok(()),
        }
    }
}

fn toy_bytes() -> Vec<u8> {
    let toy = Toy {
        count: 2,
        inner: Inner { value: 7 },
        data: 0x1000,
        handle: 5,
        pad: 0,
    };
    toy.as_bytes().to_vec()
}

#[test]
fn a_walk_visits_every_field_in_order_and_stores_the_struct_back() {
    let ioctl = Ioctl::<Recorder>::new::<ToyWalk, TOY_CMD>();
    assert_eq!(ioctl.nr(), 0x40);
    assert_eq!(ioctl.argument_size(), ArgumentSize::Struct);
    let mut args = toy_bytes();
    let mut recorder = Recorder::default();
    ioctl.walk(&mut args, &mut recorder).unwrap();
    assert_eq!(
        recorder.0,
        [
            Seen::Scalar(2),
            Seen::Scalar(7),
            Seen::Blob(0x1000, 2, Dir::Out),
            Seen::Scalar(5),
            Seen::Reserved,
        ]
    );
    let toy = Toy::read_from_bytes(&args).unwrap();
    assert_eq!((toy.count, toy.data), (2, 0));
}

#[test]
fn arguments_of_another_size_are_not_walked() {
    let ioctl = Ioctl::<Recorder>::new::<ToyWalk, TOY_CMD>();
    let mut args = toy_bytes();
    args.truncate(args.len() - 1);
    let before = args.clone();
    let mut recorder = Recorder::default();
    let struct_size = size_of::<Toy>();
    assert_eq!(
        ioctl.walk(&mut args, &mut recorder),
        Err(WalkError::Length(UnacceptedLength {
            min: struct_size,
            max: struct_size,
            got: struct_size - 1
        }))
    );
    assert_eq!(recorder.0, []);
    assert_eq!(args, before);
}

#[test]
fn a_fixed_size_ioctl_accepts_only_the_size_of_the_struct() {
    let ioctl = Ioctl::<Recorder>::new::<ToyWalk, TOY_CMD>();
    let struct_size = size_of::<Toy>();
    assert_eq!(ioctl.command(struct_size), Ok(TOY_CMD));
    assert_eq!(
        ioctl.command(struct_size + 1),
        Err(UnacceptedLength {
            min: struct_size,
            max: struct_size,
            got: struct_size + 1
        })
    );
    assert_eq!(ioctl.operation(&toy_bytes()).selector, Some(5));
    let mut longer = toy_bytes();
    longer.push(0);
    assert_eq!(ioctl.operation(&longer).selector, None);
}

#[test]
fn walking_a_caller_sized_call_checks_the_payload_then_visits_the_struct_and_the_payload() {
    let ioctl = Ioctl::<Recorder>::caller_sized::<ToyWalk, TOY_CMD>();
    assert_eq!(ioctl.argument_size(), ArgumentSize::CallerSized);
    let mut args = toy_bytes();
    args.extend_from_slice(&[1, 2, 3]);
    assert_eq!(ioctl.operation(&args).selector, Some(5));
    let mut recorder = Recorder::default();
    ioctl.walk(&mut args, &mut recorder).unwrap();
    assert_eq!(
        recorder.0,
        [
            Seen::Scalar(2),
            Seen::Scalar(7),
            Seen::Blob(0x1000, 2, Dir::Out),
            Seen::Scalar(5),
            Seen::Reserved,
            Seen::Payload([1, 2, 3].to_vec()),
        ]
    );
    let (toy, payload) = Toy::read_from_prefix(&args).unwrap();
    assert_eq!((toy.count, toy.data, payload), (2, 0, &[3, 2, 1][..]));
}

#[test]
fn a_denied_payload_stops_the_walk_before_the_struct() {
    let ioctl = Ioctl::<Recorder>::caller_sized::<ToyWalk, TOY_CMD>();
    let mut args = toy_bytes();
    args.extend_from_slice(&[0xff, 2]);
    let before = args.clone();
    let mut recorder = Recorder::default();
    assert_eq!(
        ioctl.walk(&mut args, &mut recorder),
        Err(WalkError::Visitor(()))
    );
    assert_eq!(
        recorder.0,
        [Seen::Denied(TypeId::of::<PayloadStartsWithFf>())]
    );
    assert_eq!(args, before);
}

#[test]
fn a_caller_sized_ioctl_accepts_lengths_from_the_struct_size_to_ioc_sizemask_only() {
    let ioctl = Ioctl::<Recorder>::caller_sized::<ToyWalk, TOY_CMD>();
    let resized =
        |len: usize| (0x40 << _IOC_NRSHIFT) | (u32::try_from(len).unwrap() << _IOC_SIZESHIFT);
    let (struct_size, largest_size) = (size_of::<Toy>(), _IOC_SIZEMASK as usize);
    assert_eq!(ioctl.command(struct_size), Ok(TOY_CMD));
    assert_eq!(ioctl.command(struct_size + 3), Ok(resized(struct_size + 3)));
    assert_eq!(ioctl.command(largest_size), Ok(resized(largest_size)));
    for len in [struct_size - 1, largest_size + 1] {
        let unaccepted = UnacceptedLength {
            min: struct_size,
            max: largest_size,
            got: len,
        };
        assert_eq!(ioctl.command(len), Err(unaccepted));
        assert_eq!(ioctl.operation(&std::vec![0; len]).selector, None);
    }
}

#[test]
fn a_caller_sized_call_of_a_length_that_the_ioctl_does_not_accept_is_not_walked() {
    let ioctl = Ioctl::<Recorder>::caller_sized::<ToyWalk, TOY_CMD>();
    let (struct_size, largest_size) = (size_of::<Toy>(), _IOC_SIZEMASK as usize);
    for len in [struct_size - 1, largest_size + 1] {
        let mut args = toy_bytes();
        args.resize(len, 0);
        let before = args.clone();
        let mut recorder = Recorder::default();
        assert_eq!(
            ioctl.walk(&mut args, &mut recorder),
            Err(WalkError::Length(UnacceptedLength {
                min: struct_size,
                max: largest_size,
                got: len
            }))
        );
        assert_eq!(recorder.0, []);
        assert_eq!(args, before);
    }
}
