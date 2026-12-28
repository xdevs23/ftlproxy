// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec::Vec;

use ftlproxy_core::walk::{Name, Residence, Rule, SyncUse, Visitor, Walk, WalkError};
use ftlproxy_wire::Errno;
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::{RestoreError, restore_sent_fields};

#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, PartialEq, Eq)]
#[repr(C)]
struct Pair {
    count: u32,
    file: u32,
}

struct NamedFile;

impl Walk for NamedFile {
    type Struct = Pair;

    fn walk<V: Visitor>(s: &mut Pair, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.count)?;
        v.names(&mut s.file, Name::CharacterFile)
    }
}

struct NewObject;

impl Walk for NewObject {
    type Struct = Pair;

    fn walk<V: Visitor>(s: &mut Pair, v: &mut V) -> Result<(), V::Error> {
        let new = Name::NewObject {
            size: 0,
            residence: Residence::Host,
            vm: None,
            unknown: Errno::ENOENT,
            export_refused: None,
        };
        v.names(&mut s.file, new)
    }
}

struct ZeroHigh;

impl Walk for ZeroHigh {
    type Struct = Pair;

    fn walk<V: Visitor>(s: &mut Pair, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.count, Name::CharacterFile)?;
        v.must_be_zero(&s.file)
    }
}

struct NamesACopy;

impl Walk for NamesACopy {
    type Struct = Pair;

    fn walk<V: Visitor>(s: &mut Pair, v: &mut V) -> Result<(), V::Error> {
        let mut copy = s.file;
        v.names(&mut copy, Name::CharacterFile)
    }
}

#[derive(Debug)]
struct Refused;

impl Rule for Refused {}

struct NamedGpu;

impl Walk for NamedGpu {
    type Struct = Pair;

    fn walk<V: Visitor>(s: &mut Pair, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.count)?;
        v.names(&mut s.file, Name::Gpu { absent: 0 })
    }
}

struct Denied;

impl Walk for Denied {
    type Struct = Pair;

    fn walk<V: Visitor>(_: &mut Pair, v: &mut V) -> Result<(), V::Error> {
        v.deny(&Refused)
    }
}

fn bytes(pairs: &[Pair]) -> Vec<u8> {
    pairs.as_bytes().to_vec()
}

fn pairs(bytes: &[u8]) -> Vec<Pair> {
    <[Pair]>::ref_from_bytes(bytes).unwrap().to_vec()
}

#[test]
fn each_named_field_of_a_returned_array_gets_the_value_of_the_caller_at_its_offset() {
    let mut returned = bytes(&[Pair { count: 7, file: 40 }, Pair { count: 8, file: 41 }]);
    let mut asked = Vec::new();
    restore_sent_fields::<NamedFile>(&mut returned, |offset| {
        asked.push(offset);
        u32::try_from(offset).ok()
    })
    .unwrap();
    assert_eq!(asked, [4, 12]);
    let restored = [Pair { count: 7, file: 4 }, Pair { count: 8, file: 12 }];
    assert_eq!(pairs(&returned), restored);
}

#[test]
fn a_named_field_without_a_value_of_the_caller_stops_the_restore() {
    let mut returned = bytes(&[Pair { count: 7, file: 40 }]);
    let restored = restore_sent_fields::<NamedFile>(&mut returned, |_| None);
    assert_eq!(
        restored,
        Err(WalkError::Visitor(RestoreError::OriginalMissing))
    );
}

#[test]
fn a_returned_array_that_names_a_new_thing_is_not_restored() {
    let mut returned = bytes(&[Pair { count: 7, file: 40 }]);
    let restored = restore_sent_fields::<NewObject>(&mut returned, |_| Some(1));
    assert_eq!(
        restored,
        Err(WalkError::Visitor(RestoreError::NamesNewThing))
    );
}

#[test]
fn a_returned_struct_that_its_walk_denies_is_not_restored() {
    let mut returned = bytes(&[Pair { count: 7, file: 40 }]);
    let restored = restore_sent_fields::<Denied>(&mut returned, |_| Some(1));
    assert_eq!(restored, Err(WalkError::Visitor(RestoreError::Denied)));
}

#[test]
fn a_returned_array_of_part_of_a_struct_is_not_restored() {
    let mut returned = bytes(&[Pair { count: 7, file: 40 }]);
    returned.truncate(returned.len() - 1);
    let restored = restore_sent_fields::<NamedFile>(&mut returned, |_| Some(1));
    assert_eq!(
        restored,
        Err(WalkError::Size {
            struct_size: size_of::<Pair>(),
            got: 7
        })
    );
}

#[test]
fn a_field_that_the_caller_sets_to_zero_returns_as_zero_whatever_the_callee_wrote() {
    let mut returned = bytes(&[Pair {
        count: 4,
        file: 0xffff_8000,
    }]);
    restore_sent_fields::<ZeroHigh>(&mut returned, |_| Some(9)).unwrap();
    assert_eq!(pairs(&returned), [Pair { count: 9, file: 0 }]);
}

#[test]
fn a_named_field_outside_the_returned_struct_stops_the_restore() {
    let mut returned = bytes(&[Pair { count: 7, file: 40 }]);
    let restored = restore_sent_fields::<NamesACopy>(&mut returned, |_| Some(1));
    assert_eq!(
        restored,
        Err(WalkError::Visitor(RestoreError::FieldOutside))
    );
}

#[test]
fn a_gpu_field_keeps_the_value_written_by_the_host() {
    let mut returned = bytes(&[Pair { count: 7, file: 0 }]);
    restore_sent_fields::<NamedGpu>(&mut returned, |_| Some(9)).unwrap();
    assert_eq!(pairs(&returned), [Pair { count: 7, file: 0 }]);
}

#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, PartialEq, Eq)]
#[repr(C)]
struct WithPointer {
    ptr: u64,
    len: u32,
    pad: u32,
}

struct HasBlob;

impl Walk for HasBlob {
    type Struct = WithPointer;

    fn walk<V: Visitor>(s: &mut WithPointer, v: &mut V) -> Result<(), V::Error> {
        v.optional_blob(&mut s.ptr, s.len, ftlproxy_core::walk::Dir::In)?;
        v.scalar(&mut s.len)?;
        v.reserved(&s.pad)
    }
}

#[test]
fn a_pointer_field_in_a_returned_array_gets_the_callers_pointer_back() {
    let original = WithPointer {
        ptr: 0x0000_7fff_1234_5678,
        len: 16,
        pad: 0,
    };
    let mut returned = WithPointer {
        ptr: 0x0000_5555_aaaa_bbbb,
        len: 16,
        pad: 9,
    }
    .as_bytes()
    .to_vec();
    let orig_bytes = original.as_bytes();
    restore_sent_fields::<HasBlob>(&mut returned, |offset| {
        u32::read_from_prefix(orig_bytes.get(offset..)?)
            .ok()
            .map(|(v, _)| v)
    })
    .unwrap();
    let restored = WithPointer::read_from_bytes(&returned).unwrap();
    assert_eq!(restored, original);
}

struct NamedSyncobj;

impl Walk for NamedSyncobj {
    type Struct = Pair;

    fn walk<V: Visitor>(s: &mut Pair, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.count)?;
        v.syncobj(&mut s.file, None, SyncUse::Wait)
    }
}

#[test]
fn a_syncobj_field_in_a_returned_array_gets_the_callers_handle_back() {
    let mut returned = bytes(&[Pair { count: 7, file: 40 }, Pair { count: 8, file: 41 }]);
    let mut asked = Vec::new();
    restore_sent_fields::<NamedSyncobj>(&mut returned, |offset| {
        asked.push(offset);
        u32::try_from(offset + 100).ok()
    })
    .unwrap();
    assert_eq!(asked, [4, 12]);
    assert_eq!(
        pairs(&returned),
        [
            Pair {
                count: 7,
                file: 104
            },
            Pair {
                count: 8,
                file: 112
            }
        ]
    );
}
