// SPDX-License-Identifier: GPL-3.0-only

use std::sync::PoisonError;

use ftlproxy_backend_objects::{Failure, MapRefusal};
use ftlproxy_backend_region_fake as fake;
use ftlproxy_executor::CallError;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::pages;
use ftlproxy_wire::session::ObjectId;
use ftlproxy_xe::testing::GEM_CREATE;
use vm_memory::{GuestAddress, GuestMemoryBackend, GuestMemoryMmap};

use super::setup::{Setup, run};
use super::{PAGE, RAM};
use crate::no_extensions;

#[test]
fn shared_region_ranges_are_not_guest_ram_for_objects_binds_or_watches() {
    let mut setup = Setup::new();
    setup.frontend.list_mappings_in_memory_table();
    setup.memory =
        GuestMemoryMmap::from_ranges(&[(GuestAddress(fake::BASE), 16 * pages::PAGE_SIZE)]).unwrap();
    let object = setup.create(&[run(fake::BASE, 1)]);
    let host = setup.create_host();
    let vm = setup.vm();
    assert_eq!(
        setup
            .objects
            .map(setup.executor.as_mut(), ObjectId::new(host).unwrap())
            .unwrap(),
        0
    );
    setup.frontend.add_ram(1);
    setup.memory = setup.region.update(setup.frontend.memory());
    assert!(setup.memory.find_region(GuestAddress(0)).is_some());
    assert!(setup.memory.find_region(GuestAddress(fake::BASE)).is_none());
    setup.forget_seen();

    let create = DrmXeGemCreate {
        size: PAGE,
        placement: 1,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
        ..Default::default()
    };
    let created = setup.call(
        GEM_CREATE,
        &create,
        &no_extensions(),
        Some(&[run(fake::BASE, 1)]),
    );
    assert_eq!(
        created.err().map(|error| error.errno()),
        Some(Errno::EINVAL)
    );

    let bound = setup.bind_operations(vm, &[Setup::map_operation(object, 0x9000, PAGE)]);
    assert_eq!(bound.err().map(|error| error.errno()), Some(Errno::EFAULT));
    let watched = setup.watch(object, 0);
    assert!(matches!(watched, Err(CallError::Refused(Errno::EFAULT))));
    assert_eq!(setup.seen(), []);
}

#[test]
fn an_mmap_offset_error_refuses_only_the_mapping_request() {
    let mut setup = Setup::new();
    let host = setup.create_host();
    setup.forget_seen();
    *setup
        .offset_error
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(Errno::ENOMEM);
    let mapped = setup
        .objects
        .map(setup.executor.as_mut(), ObjectId::new(host).unwrap());
    assert!(matches!(
        mapped,
        Err(Failure::Call(CallError::Refused(Errno::ENOMEM)))
    ));
    *setup
        .offset_error
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    assert_eq!(
        setup
            .objects
            .map(setup.executor.as_mut(), ObjectId::new(host).unwrap())
            .unwrap(),
        0
    );
}

#[test]
fn only_host_objects_map_through_the_render_node_file() {
    let mut setup = Setup::new();
    let host = setup.create_host();
    setup.forget_seen();
    assert_eq!(
        setup
            .objects
            .map(setup.executor.as_mut(), ObjectId::new(host).unwrap())
            .unwrap(),
        0
    );
    let guest = setup.create(&[run(RAM, 1)]);
    let mapped = setup
        .objects
        .map(setup.executor.as_mut(), ObjectId::new(guest).unwrap());
    assert!(matches!(
        mapped,
        Err(Failure::MapRefused {
            refusal: MapRefusal::NotMappable,
            ..
        })
    ));
}
