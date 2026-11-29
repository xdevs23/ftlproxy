// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::walk::{Backing, Completion};
use ftlproxy_guest::{Submitted, Wait};
use ftlproxy_uapi_xe::*;
use ftlproxy_vm::Mapping;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::VmId;
use ftlproxy_xe::testing::{VM_BIND, VM_DESTROY};
use zerocopy::FromBytes;

use super::{FIRST_ID, Setup, bind, bind_op, id, sync};
use crate::tests::BASE;

#[test]
fn a_bind_crosses_with_the_id_of_its_object_and_is_recorded_in_its_vm() {
    let mut setup = Setup::new();
    let handle = setup.create(0x4000);
    let vm = setup.vm(0);
    assert_eq!(
        setup.file.vms[&VmId::new(vm).unwrap()].completion,
        Completion::Syncobj
    );

    let mut args = bind(vm, bind_op(handle, 0x10_0000, 0x4000), 0);
    setup.forward(VM_BIND, &mut args).unwrap();
    let sent = DrmXeVmBind::read_from_bytes(&setup.sent().args).unwrap();
    let op: DrmXeVmBindOp = zerocopy::transmute!(sent.anon_1);
    assert_eq!(op.obj, FIRST_ID);
    let returned: DrmXeVmBindOp = zerocopy::transmute!(args.anon_1);
    assert_eq!(returned.obj, handle, "the caller gets its own handle back");
    let mapping = Mapping {
        start: 0x10_0000,
        end: 0x10_4000,
        object: Some(setup.file.handles[&handle].0.clone()),
        origin: 0x10_0000,
        backing: Backing::Object { offset: 0 },
        writable: true,
    };
    assert_eq!(
        setup.file.vms[&VmId::new(vm).unwrap()].bindings.mappings(),
        [mapping]
    );
    assert_eq!(
        setup.file.serialized, 2,
        "the create of the VM and the bind"
    );

    let mut destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    setup.forward(VM_DESTROY, &mut destroy).unwrap();
    assert!(setup.file.vms.is_empty());
}

#[test]
fn the_operations_of_an_array_are_recorded_from_what_was_sent() {
    let mut setup = Setup::new();
    let (one, two) = (setup.create(0x1000), setup.create(0x1000));
    let vm = setup.vm(0);
    let ops = [bind_op(one, 0, 0x1000), bind_op(two, 0x1000, 0x1000)];
    setup.write_at_base(&ops);
    let mut args = DrmXeVmBind {
        vm_id: vm,
        num_binds: 2,
        ..Default::default()
    };
    args.anon_1.bindgen_union_field[0] = BASE;
    setup.forward(VM_BIND, &mut args).unwrap();
    let sent = <[DrmXeVmBindOp; 2]>::read_from_bytes(&setup.sent().segments[0]).unwrap();
    assert_eq!([sent[0].obj, sent[1].obj], [FIRST_ID, FIRST_ID + 1]);
    let objects = setup.objects(vm);
    assert_eq!(objects, [Some(id(FIRST_ID)), Some(id(FIRST_ID + 1))]);
    assert_eq!(args.anon_1.bindgen_union_field[0], BASE);
}

#[test]
fn every_operation_of_a_bind_has_room_in_the_records_of_its_vm() {
    let mut setup = Setup::new();
    let one = setup.create(0x3000);
    let vm = setup.vm(0);
    let ops = [
        bind_op(one, 0, 0x3000),
        bind_op(one, 0x1000, 0x1000),
        bind_op(one, 0x10_0000, 0x1000),
    ];
    setup.write_at_base(&ops);
    let mut args = DrmXeVmBind {
        vm_id: vm,
        num_binds: 3,
        ..Default::default()
    };
    args.anon_1.bindgen_union_field[0] = BASE;
    setup.forward(VM_BIND, &mut args).unwrap();
    let id = Some(id(FIRST_ID));
    assert_eq!(setup.objects(vm), [id, id, id, id]);
}

#[test]
fn a_bind_without_operations_only_signals() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0);
    setup.write_at_base(&signal);
    let mut args = DrmXeVmBind {
        vm_id: vm,
        num_syncs: 1,
        syncs: BASE,
        ..Default::default()
    };
    setup.forward(VM_BIND, &mut args).unwrap();
    let sent = DrmXeVmBind::read_from_bytes(&setup.sent().args).unwrap();
    assert_eq!((sent.num_binds, sent.num_syncs), (0, 0));
    assert_eq!(setup.file.signalled, [(5, None)]);
    assert_eq!(setup.file.signalled_with, Some(Submitted::Done));
    assert!(
        !setup.file.proxy,
        "the work of a bind needs no fence of its own"
    );
    assert_eq!(setup.sent().wait, Wait::Interruptible);

    let calls = setup.host.sent.len();
    let wait = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 3, 0);
    let fence = sync(
        DRM_XE_SYNC_TYPE_USER_FENCE,
        DRM_XE_SYNC_FLAG_SIGNAL,
        BASE,
        1,
    );
    for refused in [wait, fence] {
        setup.write_at_base(&refused);
        let bound = setup.forward(VM_BIND, &mut args);
        assert_eq!(bound, Err(Errno::EOPNOTSUPP), "as xe refuses it");
    }
    assert_eq!(setup.host.sent.len(), calls);
}

#[test]
fn the_guest_runs_the_syncs_of_a_bind_and_the_host_gets_none() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);
    let fence_addr = BASE + 0x800;
    let syncs = [
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 3, 0),
        sync(
            DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ,
            DRM_XE_SYNC_FLAG_SIGNAL,
            5,
            9,
        ),
        sync(
            DRM_XE_SYNC_TYPE_USER_FENCE,
            DRM_XE_SYNC_FLAG_SIGNAL,
            fence_addr,
            42,
        ),
    ];
    setup.write_at_base(&syncs);
    let mut args = bind(vm, bind_op(handle, 0, 0x1000), 3);
    setup.forward(VM_BIND, &mut args).unwrap();

    let sent = DrmXeVmBind::read_from_bytes(&setup.sent().args).unwrap();
    assert_eq!((sent.num_syncs, sent.syncs), (0, 0));
    assert_eq!((args.num_syncs, args.syncs), (3, BASE));
    assert_eq!(setup.file.waited, [(3, None)]);
    assert_eq!(setup.file.signalled, [(5, Some(9))]);
    let fence = u64::read_from_bytes(&setup.memory.0[0x800..0x808]).unwrap();
    assert_eq!(fence, 42);
    assert_eq!(
        setup.host.woken, 1,
        "a write of a user fence wakes the waits for it"
    );
}

#[test]
fn a_failed_bind_signals_nothing_and_records_nothing() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);
    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0);
    setup.write_at_base(&signal);
    setup.host.failure = Some(Errno::EINVAL);
    let mut args = bind(vm, bind_op(handle, 0, 0x1000), 1);
    assert_eq!(setup.forward(VM_BIND, &mut args), Err(Errno::EINVAL));
    assert_eq!(setup.file.signalled, []);
    assert_eq!(
        setup.file.vms[&VmId::new(vm).unwrap()].bindings.mappings(),
        []
    );
}

#[test]
fn binds_that_xe_refuses_never_leave_the_guest() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let lr = setup.vm(DRM_XE_VM_CREATE_FLAG_LR_MODE);
    let calls = setup.host.sent.len();

    let mut unknown_vm = bind(lr + 1, bind_op(handle, 0, 0x1000), 0);
    assert_eq!(setup.forward(VM_BIND, &mut unknown_vm), Err(Errno::EINVAL));
    let mut unknown_object = bind(lr, bind_op(handle + 1, 0, 0x1000), 0);
    let bound = setup.forward(VM_BIND, &mut unknown_object);
    assert_eq!(bound, Err(Errno::ENOENT));

    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0);
    setup.write_at_base(&signal);
    let mut signalled = bind(lr, bind_op(handle, 0, 0x1000), 1);
    let bound = setup.forward(VM_BIND, &mut signalled);
    assert_eq!(
        bound,
        Err(Errno::EOPNOTSUPP),
        "a long-running VM signals no syncobj"
    );

    let fences = [
        sync(
            DRM_XE_SYNC_TYPE_USER_FENCE,
            DRM_XE_SYNC_FLAG_SIGNAL,
            BASE,
            1,
        ),
        sync(
            DRM_XE_SYNC_TYPE_USER_FENCE,
            DRM_XE_SYNC_FLAG_SIGNAL,
            BASE,
            2,
        ),
    ];
    setup.write_at_base(&fences);
    let mut two_fences = bind(lr, bind_op(handle, 0, 0x1000), 2);
    assert_eq!(setup.forward(VM_BIND, &mut two_fences), Err(Errno::EINVAL));
    let outside = sync(DRM_XE_SYNC_TYPE_USER_FENCE, DRM_XE_SYNC_FLAG_SIGNAL, 8, 1);
    setup.write_at_base(&outside);
    let mut faulting = bind(lr, bind_op(handle, 0, 0x1000), 1);
    assert_eq!(setup.forward(VM_BIND, &mut faulting), Err(Errno::EFAULT));
    assert_eq!(setup.host.sent.len(), calls);
}
