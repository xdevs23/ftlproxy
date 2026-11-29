// SPDX-License-Identifier: GPL-3.0-only

use std::os::unix::fs::FileExt;

use ftlproxy_backend_objects::{Failure, MapRefusal};
use ftlproxy_backend_region_fake as fake;
use ftlproxy_wire::pages;
use ftlproxy_xe::testing::VM_BIND;

use super::recording_session::RecordedRequest;
use super::setup::{Setup, run};
use super::{MAP, PAGE_SIZE, RAM};

#[test]
fn a_host_object_is_copied_into_the_region_once() {
    let mut setup = Setup::new();
    let object = setup.create_in_vram(2);
    setup.forget_seen();
    assert_eq!(setup.map(object).unwrap(), 0);
    let len = u32::try_from(2 * PAGE_SIZE).unwrap();
    assert_eq!(setup.seen(), [RecordedRequest::Read(object, 0, len)]);
    let mapped = setup.frontend.seen();
    assert_eq!(mapped, [fake::Seen::Map(0, 2 * PAGE_SIZE)]);
    let copy = &setup.frontend.mapped_file(0);
    let mut bytes = [0; 2 * pages::PAGE_SIZE];
    copy.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(bytes, [5; 2 * pages::PAGE_SIZE]);

    assert_eq!(setup.map(object).unwrap(), 0);
    assert_eq!(setup.seen(), [], "the copy is made once");
}

#[test]
fn a_bind_writes_what_the_guest_changed_in_a_mapped_host_object() {
    let mut setup = Setup::new();
    let object = setup.create_in_vram(2);
    let vm = setup.vm();
    setup.bind(vm, MAP, object, 0, 2 * PAGE_SIZE);
    assert_eq!(setup.seen().last(), Some(&RecordedRequest::Call(VM_BIND)));
    let offset = setup.map(object).unwrap();
    let copy = setup.frontend.mapped_file(offset);
    copy.write_all_at(&[7; 8], PAGE_SIZE + 4).unwrap();
    setup.forget_seen();

    setup.bind(vm, MAP, object, 0x10_0000, 2 * PAGE_SIZE);
    let written = RecordedRequest::Write(vec![(object, PAGE_SIZE + 4, vec![7; 8])]);
    assert_eq!(setup.seen(), [written, RecordedRequest::Call(VM_BIND)]);
}

#[test]
fn a_closed_host_object_leaves_the_region() {
    let mut setup = Setup::new();
    let object = setup.create_in_vram(1);
    assert_eq!(setup.map(object).unwrap(), 0);
    assert_eq!(setup.frontend.seen(), [fake::Seen::Map(0, PAGE_SIZE)]);
    setup.close(object);
    assert_eq!(setup.frontend.seen(), [fake::Seen::Unmap(0, PAGE_SIZE)]);
}

#[test]
fn an_object_in_guest_ram_is_not_mapped_into_the_region() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM, 1)]);
    assert!(matches!(
        setup.map(object),
        Err(Failure::MapRefused {
            refusal: MapRefusal::NotMappable,
            ..
        })
    ));
    assert!(matches!(
        setup.map(object + 1),
        Err(Failure::MapRefused {
            refusal: MapRefusal::UnknownObject,
            ..
        })
    ));
    assert_eq!(setup.frontend.seen(), []);
}

#[test]
fn a_closed_session_leaves_the_region() {
    let mut setup = Setup::new();
    let object = setup.create_in_vram(1);
    assert_eq!(setup.map(object).unwrap(), 0);
    assert_eq!(setup.frontend.seen(), [fake::Seen::Map(0, PAGE_SIZE)]);
    let Setup {
        objects, frontend, ..
    } = setup;
    drop(objects);
    assert_eq!(frontend.seen(), [fake::Seen::Unmap(0, PAGE_SIZE)]);
}

#[test]
fn a_device_without_a_region_maps_nothing() {
    let mut setup = Setup::new();
    setup.without_region();
    let object = setup.create_in_vram(1);
    assert!(matches!(
        setup.map(object),
        Err(Failure::MapRefused {
            refusal: MapRefusal::NoRegion,
            ..
        })
    ));
}
