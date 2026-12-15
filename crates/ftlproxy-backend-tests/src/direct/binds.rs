// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_backend_objects::Failure;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::pages;
use ftlproxy_wire::session::{ObjectId, SessionVm, VmId};
use ftlproxy_xe::nr::VM_BIND;

use super::recording_session::RecordedRequest;
use super::setup::{Setup, run};
use super::{PAGE, RAM};

#[test]
fn guest_ram_objects_have_backend_ids_and_close_unbinds_without_executor_calls() {
    let mut setup = Setup::new();
    let first = setup.create(&[run(RAM, 1)]);
    let second = setup.create(&[run(RAM + PAGE, 1)]);
    assert_eq!((first, second), (u32::MAX, u32::MAX - 1));
    assert_eq!(setup.seen(), []);
    let vm = setup.vm();
    setup.forget_seen();
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, first, 0x8000, PAGE);
    setup.forget_seen();
    setup.close(first);
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::DrainBinds,
            RecordedRequest::Unbind(created(vm), 0x8000..0x9000),
        ]
    );
    let object = ObjectId::new(first).unwrap();
    let usage = setup.objects.usage();
    assert_eq!(usage.object_mappings(created(vm), object), []);
    assert_eq!(usage.every_mapping_of(object), []);
    setup.bind(vm, DRM_XE_VM_BIND_OP_UNMAP_ALL, first, 0, 0);
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Bind {
                runs: vec![],
                unmaps: vec![],
                operations: 1,
            },
            RecordedRequest::Call(VM_BIND),
        ]
    );
}

#[test]
fn a_zero_length_guest_map_is_refused_before_the_whole_bind_runs() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM, 1)]);
    let vm = setup.vm();
    setup.forget_seen();
    for offset in [0, PAGE] {
        let mut zero = Setup::map_operation(object, 0x9000, 0);
        zero.anon_1.bindgen_union_field = [offset];
        let failed = setup.bind_operations(vm, &[zero]);
        assert!(
            matches!(
                failed,
                Err(Failure::Refused {
                    nr: VM_BIND,
                    errno: Errno::EINVAL,
                    ..
                })
            ),
            "the session thread logs the refusal, which no executor saw"
        );
        assert_eq!(setup.seen(), []);
    }
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, object, 0x9000, PAGE);
    setup.forget_seen();
    let zero = Setup::map_operation(object, 0xa000, 0);
    let replacement = Setup::map_operation(object, 0x9000, PAGE);
    let failed = setup.bind_operations(vm, &[replacement, zero]);
    assert_eq!(failed.err().map(|error| error.errno()), Some(Errno::EINVAL));
    assert_eq!(setup.seen(), []);
    let mappings = setup
        .objects
        .usage()
        .object_mappings(created(vm), ObjectId::new(object).unwrap());
    assert_eq!(
        mappings,
        std::iter::once(0x9000..0xa000).collect::<Vec<_>>()
    );
}

#[test]
fn a_raw_cpu_mirror_of_a_guest_object_is_refused() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM, 1)]);
    let vm = setup.vm();
    setup.forget_seen();
    let mut mirror = Setup::map_operation(object, 0x9000, PAGE);
    mirror.flags = DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR;
    let failed = setup.bind_operations(vm, &[mirror]);
    assert_eq!(failed.err().map(|error| error.errno()), Some(Errno::EINVAL));
    assert_eq!(setup.seen(), []);
}

#[test]
fn page_runs_expand_one_bind_and_unmap_all_uses_the_binding_records() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM + 0x2000, 1), run(RAM + 0x5000, 2)]);
    let vm = setup.vm();
    setup.forget_seen();
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, object, 0x9000, 3 * PAGE);
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Bind {
                runs: vec![
                    (0x9000, 0x2000, pages::PAGE_SIZE),
                    (0xa000, 0x5000, 2 * pages::PAGE_SIZE),
                ],
                unmaps: vec![],
                operations: 2,
            },
            RecordedRequest::Call(VM_BIND),
        ]
    );
    setup.bind(vm, DRM_XE_VM_BIND_OP_UNMAP_ALL, object, 0, 0);
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Bind {
                runs: vec![],
                unmaps: std::iter::once(0x9000..0xc000).collect(),
                operations: 1,
            },
            RecordedRequest::Call(VM_BIND),
        ]
    );
}

#[test]
fn a_host_map_releases_the_guest_mapping_it_replaces() {
    let mut setup = Setup::new();
    let guest = setup.create(&[run(RAM, 1)]);
    let host = setup.create_host();
    let vm = setup.vm();
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, guest, 0x9000, PAGE);
    setup.forget_seen();
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, host, 0x9000, PAGE);
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Bind {
                runs: vec![],
                unmaps: std::iter::once(0x9000..0xa000).collect(),
                operations: 1,
            },
            RecordedRequest::Call(VM_BIND),
        ]
    );
}

#[test]
fn unmap_all_leaves_a_host_object_that_replaced_the_guest_mapping() {
    let mut setup = Setup::new();
    let guest = setup.create(&[run(RAM, 1)]);
    let host = setup.create_host();
    let vm = setup.vm();
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, guest, 0x9000, PAGE);
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, host, 0x9000, PAGE);
    setup.forget_seen();
    setup.bind(vm, DRM_XE_VM_BIND_OP_UNMAP_ALL, guest, 0, 0);
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Bind {
                runs: vec![],
                unmaps: vec![],
                operations: 0,
            },
            RecordedRequest::Call(VM_BIND),
        ]
    );
    let vm = created(vm);
    let host = ObjectId::new(host).unwrap();
    assert_eq!(
        setup.objects.usage().object_mappings(vm, host),
        std::iter::once(0x9000..0xa000).collect::<Vec<_>>()
    );
}

#[test]
fn unmap_all_replays_replacements_earlier_in_the_same_atomic_bind() {
    let mut setup = Setup::new();
    let guest = setup.create(&[run(RAM, 2)]);
    let host = setup.create_host();
    let vm = setup.vm();
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, guest, 0x9000, 2 * PAGE);
    setup.forget_seen();
    setup
        .bind_operations(
            vm,
            &[
                Setup::map_operation(host, 0xa000, PAGE),
                Setup::unmap_all(guest),
            ],
        )
        .unwrap();
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Bind {
                runs: vec![],
                unmaps: vec![0xa000..0xb000, 0x9000..0xa000],
                operations: 2,
            },
            RecordedRequest::Call(VM_BIND),
        ]
    );
    let vm = created(vm);
    let guest = ObjectId::new(guest).unwrap();
    let host = ObjectId::new(host).unwrap();
    assert_eq!(setup.objects.usage().object_mappings(vm, guest), []);
    assert_eq!(
        setup.objects.usage().object_mappings(vm, host),
        std::iter::once(0xa000..0xb000).collect::<Vec<_>>()
    );
}

#[test]
fn unmap_all_leaves_a_host_object_mapped_earlier_in_the_same_atomic_bind() {
    let mut setup = Setup::new();
    let guest = setup.create(&[run(RAM, 1)]);
    let host = setup.create_host();
    let vm = setup.vm();
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, guest, 0x9000, PAGE);
    setup.forget_seen();
    setup
        .bind_operations(
            vm,
            &[
                Setup::map_operation(host, 0x9000, PAGE),
                Setup::unmap_all(guest),
            ],
        )
        .unwrap();
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Bind {
                runs: vec![],
                unmaps: std::iter::once(0x9000..0xa000).collect(),
                operations: 1,
            },
            RecordedRequest::Call(VM_BIND),
        ]
    );
    let vm = created(vm);
    let host = ObjectId::new(host).unwrap();
    assert_eq!(
        setup.objects.usage().object_mappings(vm, host),
        std::iter::once(0x9000..0xa000).collect::<Vec<_>>()
    );
}

#[test]
fn unmap_all_covers_an_earlier_map_of_the_same_atomic_bind() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM, 1)]);
    let vm = setup.vm();
    setup.forget_seen();
    let map = Setup::map_operation(object, 0x9000, PAGE);
    setup
        .bind_operations(vm, &[map, Setup::unmap_all(object)])
        .unwrap();
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Bind {
                runs: vec![(0x9000, 0, pages::PAGE_SIZE)],
                unmaps: std::iter::once(0x9000..0xa000).collect(),
                operations: 2,
            },
            RecordedRequest::Call(VM_BIND),
        ]
    );
}

fn created(vm: u32) -> SessionVm {
    SessionVm::Created(VmId::new(vm).unwrap())
}
