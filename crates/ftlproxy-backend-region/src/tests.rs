// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;

use vm_memory::{GuestAddress, GuestMemoryBackend};

use crate::fake::{BASE, Running};
use crate::setup::{PAGE, Setup, files, never, object};

#[test]
fn ranges_of_mappings_in_the_memory_table_are_no_guest_ram() {
    let setup = Setup::new(PAGE.get());
    setup.fake.list_mappings_in_memory_table();
    setup.fake.add_ram(1);
    let [file]: [File; 1] = files();
    let _offset = setup.map(object(1, 1), &file, PAGE.get()).unwrap();
    let ram = setup.region.update(setup.fake.memory());
    assert!(ram.find_region(GuestAddress(0)).is_some());
    assert!(ram.find_region(GuestAddress(BASE)).is_none(), "mapped");
    setup.fake.refuse_next(1);
    setup.region.unmap(0, object(1, 1), &Running(never));
    let ram = setup.region.update(setup.fake.memory());
    assert!(
        ram.find_region(GuestAddress(BASE)).is_none(),
        "the frontend refused to unmap it"
    );
}

#[test]
fn a_memory_table_without_mappings_is_all_guest_ram() {
    let setup = Setup::new(PAGE.get());
    setup.fake.add_ram(2);
    let [file]: [File; 1] = files();
    let _offset = setup.map(object(1, 1), &file, PAGE.get()).unwrap();
    let memory = setup.fake.memory();
    let ram = setup.region.update(memory.clone());
    assert_eq!(ram.num_regions(), memory.num_regions());
    assert_eq!(ram.num_regions(), 2);
}
