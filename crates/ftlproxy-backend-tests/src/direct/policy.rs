// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_backend_objects::Failure;
use ftlproxy_executor::Denied;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_xe::nr::{EXEC, EXEC_QUEUE_CREATE, GEM_CREATE, VM_BIND, VM_CREATE};
use zerocopy::IntoBytes;

use super::setup::{Setup, run};
use super::{PAGE, RAM};
use crate::no_extensions;

#[test]
fn backend_only_calls_still_enforce_the_host_policy() {
    let mut setup = Setup::new();
    let create = DrmXeGemCreate {
        size: 0,
        placement: 1,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
        ..Default::default()
    };
    let failed = setup.call(GEM_CREATE, &create, &no_extensions(), Some(&[]));
    assert_eq!(failed.err().map(|error| error.errno()), Some(Errno::EINVAL));
    assert_eq!(setup.seen(), []);
}

#[test]
fn a_use_that_the_policy_denies_fails_with_the_reason() {
    let mut setup = Setup::new();
    let fault = DrmXeVmCreate {
        flags: DRM_XE_VM_CREATE_FLAG_LR_MODE | DRM_XE_VM_CREATE_FLAG_FAULT_MODE,
        ..Default::default()
    };
    let failed = setup.call(VM_CREATE, &fault, &[], None);
    let Err(Failure::Denied {
        nr: VM_CREATE,
        selector: None,
        denied: denied @ Denied::Use(_),
    }) = failed
    else {
        panic!("{failed:?}");
    };
    assert_eq!(denied.to_string(), "the use VmCreateFlag(4) is not allowed");
    assert_eq!(setup.seen(), []);
}

#[test]
fn creating_a_queue_for_an_unknown_vm_fails_with_the_error_of_the_walk() {
    let mut setup = Setup::new();
    let create = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id: 99,
        ..Default::default()
    };
    let mut segments = no_extensions();
    ftlproxy_wire::segment::append(
        &mut segments,
        DrmXeEngineClassInstance::default().as_bytes(),
    )
    .unwrap();
    let failed = setup.call(EXEC_QUEUE_CREATE, &create, &segments, None);
    assert!(
        matches!(
            failed,
            Err(Failure::Refused {
                nr: EXEC_QUEUE_CREATE,
                errno: Errno::ENOENT,
                ..
            })
        ),
        "{failed:?}"
    );
    assert_eq!(setup.seen(), []);
}

#[test]
fn walker_refusals_in_direct_mode_preserve_non_einval_errnos() {
    let mut setup = Setup::new();
    let vm = setup.vm();
    setup.forget_seen();

    let empty_bind = DrmXeVmBind {
        vm_id: vm,
        num_binds: 0,
        num_syncs: 1,
        ..Default::default()
    };
    let wait_sync = DrmXeSync {
        type_: DRM_XE_SYNC_TYPE_SYNCOBJ,
        flags: 0,
        ..Default::default()
    };
    let mut segments = Vec::new();
    ftlproxy_wire::segment::append(&mut segments, wait_sync.as_bytes()).unwrap();
    let failed = setup.call(VM_BIND, &empty_bind, &segments, None);
    let Err(
        ref error @ Failure::Denied {
            nr: VM_BIND,
            denied: Denied::Walk(_),
            ..
        },
    ) = failed
    else {
        panic!("{failed:?}");
    };
    assert_eq!(error.errno(), Errno::EOPNOTSUPP);
    assert_eq!(setup.seen(), []);

    let mut lr_setup = Setup::new();
    let lr_vm = lr_setup
        .call(
            VM_CREATE,
            &DrmXeVmCreate {
                flags: DRM_XE_VM_CREATE_FLAG_LR_MODE,
                ..Default::default()
            },
            &[],
            None,
        )
        .unwrap()
        .0
        .vm_id;
    let queue = lr_setup.queue(lr_vm);
    lr_setup.forget_seen();

    let exec = DrmXeExec {
        exec_queue_id: queue,
        num_syncs: 1,
        num_batch_buffer: 1,
        ..Default::default()
    };
    let signal_sync = DrmXeSync {
        type_: DRM_XE_SYNC_TYPE_SYNCOBJ,
        flags: DRM_XE_SYNC_FLAG_SIGNAL,
        ..Default::default()
    };
    let mut exec_segments = Vec::new();
    ftlproxy_wire::segment::append(&mut exec_segments, signal_sync.as_bytes()).unwrap();
    let failed = lr_setup.call(EXEC, &exec, &exec_segments, None);
    let Err(
        ref error @ Failure::Denied {
            nr: EXEC,
            denied: Denied::Walk(_),
            ..
        },
    ) = failed
    else {
        panic!("{failed:?}");
    };
    assert_eq!(error.errno(), Errno::EOPNOTSUPP);
    assert_eq!(lr_setup.seen(), []);
}

#[test]
fn host_policy_denials_in_direct_mode_preserve_non_einval_errnos() {
    let mut setup = Setup::new();
    let vm = setup.vm();
    setup.forget_seen();

    let ext = |name, property, value| {
        let mut ext = DrmXeExtSetProperty {
            base: DrmXeUserExtension {
                name,
                ..Default::default()
            },
            property,
            ..Default::default()
        };
        ext.anon_1.bindgen_union_field = [value];
        ext
    };

    for (property, value, expected) in [
        (
            DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE,
            u64::from(DRM_XE_PXP_TYPE_HWDRM),
            Errno::ENODEV,
        ),
        (DRM_XE_EXEC_QUEUE_SET_PROPERTY_MULTI_GROUP, 1, Errno::ENODEV),
        (DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE, 99, Errno::EINVAL),
    ] {
        let create = DrmXeExecQueueCreate {
            width: 1,
            num_placements: 1,
            vm_id: vm,
            ..Default::default()
        };
        let prop = ext(DRM_XE_EXEC_QUEUE_EXTENSION_SET_PROPERTY, property, value);
        let mut segments = Vec::new();
        ftlproxy_wire::segment::append(&mut segments, prop.as_bytes()).unwrap();
        ftlproxy_wire::segment::append(
            &mut segments,
            DrmXeEngineClassInstance::default().as_bytes(),
        )
        .unwrap();
        let failed = setup.call(EXEC_QUEUE_CREATE, &create, &segments, None);
        assert_eq!(failed.err().map(|error| error.errno()), Some(expected));
        assert_eq!(setup.seen(), []);
    }

    let gem_create = DrmXeGemCreate {
        size: PAGE,
        placement: 1,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
        ..Default::default()
    };
    let hwdrm = ext(
        DRM_XE_GEM_CREATE_EXTENSION_SET_PROPERTY,
        DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE,
        u64::from(DRM_XE_PXP_TYPE_HWDRM),
    );
    let mut segments = Vec::new();
    ftlproxy_wire::segment::append(&mut segments, hwdrm.as_bytes()).unwrap();
    let failed = setup.call(GEM_CREATE, &gem_create, &segments, Some(&[run(RAM, 1)]));
    assert_eq!(failed.err().map(|error| error.errno()), Some(Errno::ENODEV));
    assert_eq!(setup.seen(), []);

    let none = ext(
        DRM_XE_GEM_CREATE_EXTENSION_SET_PROPERTY,
        DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE,
        u64::from(DRM_XE_PXP_TYPE_NONE),
    );
    let mut none_segments = Vec::new();
    ftlproxy_wire::segment::append(&mut none_segments, none.as_bytes()).unwrap();
    let created = setup.call(
        GEM_CREATE,
        &gem_create,
        &none_segments,
        Some(&[run(RAM, 1)]),
    );
    assert!(created.is_ok(), "{created:?}");
}

#[test]
fn direct_vm_bind_checks_completion_and_accepts_valid_non_empty_sync() {
    let mut setup = Setup::new();
    let vm = setup.vm();
    let object = setup.create(&[run(RAM, 1)]);
    setup.forget_seen();

    let unknown_vm_bind = DrmXeVmBind {
        vm_id: 999,
        num_binds: 0,
        ..Default::default()
    };
    let failed = setup.call(VM_BIND, &unknown_vm_bind, &[], None);
    assert!(
        matches!(
            failed,
            Err(Failure::Refused {
                nr: VM_BIND,
                errno: Errno::EINVAL,
                ..
            })
        ),
        "{failed:?}"
    );
    assert_eq!(setup.seen(), []);

    let mut valid_bind = DrmXeVmBind {
        vm_id: vm,
        num_binds: 1,
        num_syncs: 1,
        ..Default::default()
    };
    let op: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut valid_bind.anon_1);
    *op = Setup::map_operation(object, 0x4000, PAGE);
    let mut wait_sync = DrmXeSync {
        type_: DRM_XE_SYNC_TYPE_SYNCOBJ,
        flags: 0,
        ..Default::default()
    };
    wait_sync.anon_1.bindgen_union_field = [1];
    let mut segments = Vec::new();
    ftlproxy_wire::segment::append(&mut segments, wait_sync.as_bytes()).unwrap();
    let bound = setup.call(VM_BIND, &valid_bind, &segments, None);
    assert!(bound.is_ok(), "{bound:?}");

    let mut lr_setup = Setup::new();
    let lr_object = lr_setup.create(&[run(RAM, 1)]);
    let lr_vm = lr_setup
        .call(
            VM_CREATE,
            &DrmXeVmCreate {
                flags: DRM_XE_VM_CREATE_FLAG_LR_MODE,
                ..Default::default()
            },
            &[],
            None,
        )
        .unwrap()
        .0
        .vm_id;
    lr_setup.forget_seen();

    let mut lr_bind = DrmXeVmBind {
        vm_id: lr_vm,
        num_binds: 1,
        num_syncs: 1,
        ..Default::default()
    };
    let lr_op: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut lr_bind.anon_1);
    *lr_op = Setup::map_operation(lr_object, 0x8000, PAGE);
    let mut signal_sync = DrmXeSync {
        type_: DRM_XE_SYNC_TYPE_SYNCOBJ,
        flags: DRM_XE_SYNC_FLAG_SIGNAL,
        ..Default::default()
    };
    signal_sync.anon_1.bindgen_union_field = [1];
    let mut lr_segments = Vec::new();
    ftlproxy_wire::segment::append(&mut lr_segments, signal_sync.as_bytes()).unwrap();
    let failed = lr_setup.call(VM_BIND, &lr_bind, &lr_segments, None);
    let Err(
        ref error @ Failure::Denied {
            nr: VM_BIND,
            denied: Denied::Walk(_),
            ..
        },
    ) = failed
    else {
        panic!("{failed:?}");
    };
    assert_eq!(error.errno(), Errno::EOPNOTSUPP);
    assert_eq!(lr_setup.seen(), []);
}

fn set_property_ext(name: u32, property: u32, value: u64, pad: u32) -> DrmXeExtSetProperty {
    let mut ext = DrmXeExtSetProperty {
        base: DrmXeUserExtension {
            name,
            ..Default::default()
        },
        property,
        pad,
        ..Default::default()
    };
    ext.anon_1.bindgen_union_field = [value];
    ext
}

#[test]
fn direct_exec_queue_extensions_allow_priority_and_check_reserved_before_uses() {
    let mut setup = Setup::new();
    let vm = setup.vm();
    setup.forget_seen();

    let create_queue = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id: vm,
        ..Default::default()
    };
    let priority = set_property_ext(
        DRM_XE_EXEC_QUEUE_EXTENSION_SET_PROPERTY,
        DRM_XE_EXEC_QUEUE_SET_PROPERTY_PRIORITY,
        1,
        0,
    );
    let mut segments = Vec::new();
    ftlproxy_wire::segment::append(&mut segments, priority.as_bytes()).unwrap();
    ftlproxy_wire::segment::append(
        &mut segments,
        DrmXeEngineClassInstance::default().as_bytes(),
    )
    .unwrap();
    let created = setup.call(EXEC_QUEUE_CREATE, &create_queue, &segments, None);
    assert!(created.is_ok(), "{created:?}");
    setup.forget_seen();

    let bad_pad_queue = set_property_ext(
        DRM_XE_EXEC_QUEUE_EXTENSION_SET_PROPERTY,
        DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE,
        u64::from(DRM_XE_PXP_TYPE_HWDRM),
        1,
    );
    let mut bad_pad_segments = Vec::new();
    ftlproxy_wire::segment::append(&mut bad_pad_segments, bad_pad_queue.as_bytes()).unwrap();
    ftlproxy_wire::segment::append(
        &mut bad_pad_segments,
        DrmXeEngineClassInstance::default().as_bytes(),
    )
    .unwrap();
    let failed = setup.call(EXEC_QUEUE_CREATE, &create_queue, &bad_pad_segments, None);
    assert!(
        matches!(
            failed,
            Err(Failure::Denied {
                nr: EXEC_QUEUE_CREATE,
                denied: Denied::Reserved,
                ..
            })
        ),
        "{failed:?}"
    );
    assert_eq!(failed.unwrap_err().errno(), Errno::EINVAL);
    assert_eq!(setup.seen(), []);
}

#[test]
fn direct_gem_create_extensions_enforce_max_links_and_check_reserved_before_uses() {
    let mut setup = Setup::new();
    let gem_create = DrmXeGemCreate {
        size: PAGE,
        placement: 1,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
        ..Default::default()
    };
    let bad_pad_gem = set_property_ext(
        DRM_XE_GEM_CREATE_EXTENSION_SET_PROPERTY,
        DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE,
        u64::from(DRM_XE_PXP_TYPE_HWDRM),
        1,
    );
    let mut bad_pad_gem_segments = Vec::new();
    ftlproxy_wire::segment::append(&mut bad_pad_gem_segments, bad_pad_gem.as_bytes()).unwrap();
    let failed = setup.call(
        GEM_CREATE,
        &gem_create,
        &bad_pad_gem_segments,
        Some(&[run(RAM, 1)]),
    );
    assert!(
        matches!(
            failed,
            Err(Failure::Denied {
                nr: GEM_CREATE,
                denied: Denied::Reserved,
                ..
            })
        ),
        "{failed:?}"
    );
    assert_eq!(failed.unwrap_err().errno(), Errno::EINVAL);
    assert_eq!(setup.seen(), []);

    let none_link = set_property_ext(
        DRM_XE_GEM_CREATE_EXTENSION_SET_PROPERTY,
        DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE,
        u64::from(DRM_XE_PXP_TYPE_NONE),
        0,
    );
    let too_many = [none_link; 17];
    let mut too_many_segments = Vec::new();
    ftlproxy_wire::segment::append(&mut too_many_segments, too_many.as_bytes()).unwrap();
    let failed = setup.call(
        GEM_CREATE,
        &gem_create,
        &too_many_segments,
        Some(&[run(RAM, 1)]),
    );
    assert!(
        matches!(
            failed,
            Err(Failure::Refused {
                nr: GEM_CREATE,
                errno: Errno::E2BIG,
                ..
            })
        ),
        "{failed:?}"
    );
    assert_eq!(setup.seen(), []);
}
