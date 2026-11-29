// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec;
use alloc::vec::Vec;

use super::*;

const PAGE: u64 = 0x1000;

fn map(addr: u64, range: u64, offset: u64) -> Binding {
    Binding::Map {
        addr,
        range,
        backing: Backing::Object { offset },
        writable: true,
    }
}

fn mapping(start: u64, end: u64, object: u32, origin: u64, offset: u64) -> Mapping<u32> {
    Mapping {
        start,
        end,
        object: Some(object),
        origin,
        backing: Backing::Object { offset },
        writable: true,
    }
}

fn bindings(operations: usize) -> Bindings<Vec<Mapping<u32>>> {
    let mut bindings = Bindings::new(Vec::new());
    bindings.reserve(operations).unwrap();
    bindings
}

fn objects(vm: &Bindings<Vec<Mapping<u32>>>) -> Vec<Option<u32>> {
    vm.mappings().iter().map(|m| m.object).collect()
}

#[test]
fn a_map_in_the_middle_of_another_splits_it_and_keeps_its_origin() {
    let mut vm = bindings(2);
    vm.apply(Some(1), map(0, 8 * PAGE, 0)).unwrap();
    vm.apply(Some(2), map(2 * PAGE, PAGE, 5 * PAGE)).unwrap();
    assert_eq!(
        vm.mappings(),
        [
            mapping(0, 2 * PAGE, 1, 0, 0),
            mapping(2 * PAGE, 3 * PAGE, 2, 2 * PAGE, 5 * PAGE),
            mapping(3 * PAGE, 8 * PAGE, 1, 0, 0),
        ]
    );
}

#[test]
fn a_map_over_several_mappings_replaces_what_it_covers() {
    let mut vm = bindings(4);
    vm.apply(Some(1), map(0, 2 * PAGE, 0)).unwrap();
    vm.apply(Some(2), map(2 * PAGE, 2 * PAGE, 0)).unwrap();
    vm.apply(Some(3), map(4 * PAGE, 2 * PAGE, 0)).unwrap();
    vm.apply(Some(4), map(PAGE, 4 * PAGE, 0)).unwrap();
    assert_eq!(
        vm.mappings(),
        [
            mapping(0, PAGE, 1, 0, 0),
            mapping(PAGE, 5 * PAGE, 4, PAGE, 0),
            mapping(5 * PAGE, 6 * PAGE, 3, 4 * PAGE, 0),
        ]
    );
}

#[test]
fn unmaps_remove_ranges_or_every_range_of_an_object() {
    let mut vm = bindings(6);
    vm.apply(Some(1), map(0, 4 * PAGE, 0)).unwrap();
    vm.apply(Some(2), map(8 * PAGE, PAGE, 0)).unwrap();
    vm.apply(Some(1), map(16 * PAGE, PAGE, 0)).unwrap();
    let unmap = Binding::Unmap {
        addr: PAGE,
        range: PAGE,
    };
    vm.apply(None, unmap).unwrap();
    assert_eq!(objects(&vm), [Some(1), Some(1), Some(2), Some(1)]);
    let across = Binding::Unmap {
        addr: 3 * PAGE,
        range: 14 * PAGE,
    };
    vm.apply(None, across).unwrap();
    assert_eq!(
        vm.mappings(),
        [
            mapping(0, PAGE, 1, 0, 0),
            mapping(2 * PAGE, 3 * PAGE, 1, 0, 0)
        ]
    );
    vm.apply(Some(2), map(8 * PAGE, PAGE, 0)).unwrap();
    vm.apply(Some(1), Binding::UnmapAll).unwrap();
    assert_eq!(objects(&vm), [Some(2)]);
    vm.apply(Some(2), Binding::Keep).unwrap();
    assert_eq!(objects(&vm), [Some(2)]);
}

#[test]
fn null_and_memory_ranges_have_no_object() {
    let mut vm = bindings(2);
    let null = Binding::Map {
        addr: 0,
        range: 2 * PAGE,
        backing: Backing::Null,
        writable: true,
    };
    let memory = Binding::Map {
        addr: 4 * PAGE,
        range: 2 * PAGE,
        backing: Backing::Memory { addr: 0x7f00_0000 },
        writable: true,
    };
    vm.apply(None, null).unwrap();
    vm.apply(None, memory).unwrap();
    assert_eq!(objects(&vm), [None, None]);
    assert_eq!(
        vm.mappings()[1].backing,
        Backing::Memory { addr: 0x7f00_0000 }
    );
}

#[test]
fn the_room_of_a_bind_suffices_for_the_worst_split_of_each_operation() {
    let mut vm = bindings(3);
    vm.apply(Some(1), map(0, 8 * PAGE, 0)).unwrap();
    vm.apply(Some(2), map(2 * PAGE, PAGE, 0)).unwrap();
    let unmap = Binding::Unmap {
        addr: 5 * PAGE,
        range: PAGE,
    };
    vm.apply(None, unmap).unwrap();
    assert_eq!(objects(&vm), vec![Some(1), Some(2), Some(1), Some(1)]);
    vm.reserve(1).unwrap();
    vm.apply(Some(3), map(6 * PAGE + 8, 8, 0)).unwrap();
    assert_eq!(
        vm.apply(Some(4), map(PAGE, 8, 0)),
        Err(OutOfMemory),
        "a split without room fails"
    );
}

#[test]
fn an_address_finds_the_place_in_the_object_that_maps_all_of_its_bytes() {
    let mut vm = bindings(3);
    vm.apply(Some(1), map(0, 2 * PAGE, 0)).unwrap();
    vm.apply(Some(2), map(0x800, 0x400, 2 * PAGE)).unwrap();
    vm.apply(
        None,
        Binding::Map {
            addr: 4 * PAGE,
            range: PAGE,
            backing: Backing::Null,
            writable: true,
        },
    )
    .unwrap();
    let at = |addr| vm.object_at(addr, 8);
    let place = |object, offset| Some(ObjectOffset { object, offset });
    assert_eq!(
        at(0xc08),
        place(1, 0xc08),
        "the tail of a split has the origin of the mapping"
    );
    assert_eq!(at(0x810), place(2, 2 * PAGE + 0x10));
    assert_eq!(at(2 * PAGE - 8), place(1, 2 * PAGE - 8));
    assert_eq!(at(0x7fc), None, "the bytes cross into another mapping");
    assert_eq!(at(2 * PAGE), None, "nothing is mapped there");
    assert_eq!(at(4 * PAGE), None, "no object backs it");
    assert_eq!(vm.object_at(u64::MAX - 4, 8), None);
}
