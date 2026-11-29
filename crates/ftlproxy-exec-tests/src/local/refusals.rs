// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_executor::{CallError, Session};
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::{Errno, SessionId};
use zerocopy::IntoBytes;

use super::{
    LocalSession, SIZE, bind, call, call_for_effect, create, create_vm, list, no_extensions,
    session, session_on_node,
};
use crate::fake::FIRST_HANDLE;

fn denied<T: IntoBytes + zerocopy::Immutable>(
    session: &mut LocalSession,
    cmd: u32,
    args: &T,
    segments: &[u8],
) -> bool {
    let called = session.call(ftlproxy_uapi::ioc_nr(cmd), args.as_bytes(), segments);
    matches!(called, Err(CallError::Denied(_)))
}

#[test]
fn a_denied_use_never_reaches_the_kernel_and_an_allowed_one_does() {
    let (node, mut session) = session();
    let vm = |flags| DrmXeVmCreate {
        flags,
        ..Default::default()
    };
    let lr = DRM_XE_VM_CREATE_FLAG_LR_MODE;
    let fault = vm(lr | DRM_XE_VM_CREATE_FLAG_FAULT_MODE);
    assert!(denied(&mut session, DRM_IOCTL_XE_VM_CREATE, &fault, &[]));
    let lr_vm = call(&mut session, DRM_IOCTL_XE_VM_CREATE, &vm(lr), &[]).unwrap();

    let object = create(&mut session);
    let map = DrmXeVmBindOp {
        obj: object,
        range: SIZE.into(),
        op: DRM_XE_VM_BIND_OP_MAP,
        ..Default::default()
    };
    let userptr = DrmXeVmBindOp {
        obj: 0,
        op: DRM_XE_VM_BIND_OP_MAP_USERPTR,
        ..map
    };
    let two = DrmXeVmBind {
        vm_id: lr_vm.vm_id,
        num_binds: 2,
        ..Default::default()
    };
    let ops = |second: DrmXeVmBindOp| list(&[&[map.as_bytes(), second.as_bytes()].concat()]);
    assert!(denied(
        &mut session,
        DRM_IOCTL_XE_VM_BIND,
        &two,
        &ops(userptr)
    ));
    assert_eq!(node.state().bound, Vec::<u32>::new());
    call_for_effect(&mut session, DRM_IOCTL_XE_VM_BIND, &two, &ops(map)).unwrap();
    assert_eq!(node.state().bound, [FIRST_HANDLE + 1; 2]);
}

#[test]
fn a_call_fails_on_a_vm_that_its_session_did_not_create() {
    let (node, mut session) = session();
    let object = create(&mut session);
    let (mut other_session, _other_events_kept_open) = session_on_node(&node, SessionId(2));
    let vm_id = create_vm(&mut other_session, 0);
    let bind_other = call(
        &mut session,
        DRM_IOCTL_XE_VM_BIND,
        &bind(vm_id, object),
        &[],
    );
    assert_eq!(bind_other.err(), Some(Errno::EINVAL));
    let destroy = DrmXeVmDestroy {
        vm_id,
        ..Default::default()
    };
    let destroy_other = call(&mut session, DRM_IOCTL_XE_VM_DESTROY, &destroy, &[]);
    assert_eq!(destroy_other.err(), Some(Errno::ENOENT));
    let queue = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id,
        ..Default::default()
    };
    let render = DrmXeEngineClassInstance::default();
    let segments = list(&[&[], render.as_bytes()]);
    let queue_other = call(
        &mut session,
        DRM_IOCTL_XE_EXEC_QUEUE_CREATE,
        &queue,
        &segments,
    );
    assert_eq!(queue_other.err(), Some(Errno::ENOENT));
    let property = DrmXeVmGetProperty {
        vm_id,
        property: DRM_XE_VM_GET_PROPERTY_FAULTS,
        ..Default::default()
    };
    let got = call(&mut session, DRM_IOCTL_XE_VM_GET_PROPERTY, &property, &[]);
    assert_eq!(got.err(), Some(Errno::ENOENT), "a property");
    let query = DrmXeVmQueryMemRangeAttr {
        vm_id,
        range: SIZE.into(),
        ..Default::default()
    };
    let got = call(
        &mut session,
        DRM_IOCTL_XE_VM_QUERY_MEM_RANGE_ATTRS,
        &query,
        &[],
    );
    assert_eq!(got.err(), Some(Errno::EINVAL), "the attributes of a range");
    let advice = DrmXeMadvise {
        vm_id,
        range: SIZE.into(),
        type_: DRM_XE_MEM_RANGE_ATTR_PAT,
        ..Default::default()
    };
    let got = call(&mut session, DRM_IOCTL_XE_MADVISE, &advice, &[]);
    assert_eq!(got.err(), Some(Errno::EINVAL), "an advice");
    let in_vm = DrmXeGemCreate {
        size: SIZE.into(),
        vm_id,
        placement: 1,
        cpu_caching: 1,
        ..Default::default()
    };
    let got = call(
        &mut session,
        DRM_IOCTL_XE_GEM_CREATE,
        &in_vm,
        &no_extensions(),
    );
    assert_eq!(got.err(), Some(Errno::ENOENT), "an object of the VM");
    assert_eq!(node.state().bound, Vec::<u32>::new());
    assert_eq!(node.state().queues, Vec::<u32>::new());
    let vm = create_vm(&mut session, 0);
    call_for_effect(&mut session, DRM_IOCTL_XE_VM_BIND, &bind(vm, object), &[]).unwrap();
    assert_eq!(node.state().bound, [FIRST_HANDLE]);
}

#[test]
fn a_session_refuses_set_unused_fields_by_itself() {
    let (_, mut session) = session();
    let object = create(&mut session);
    let vm = create_vm(&mut session, 0);
    let extended = DrmXeVmBind {
        extensions: 0x1000,
        ..bind(vm, object)
    };
    assert!(denied(&mut session, DRM_IOCTL_XE_VM_BIND, &extended, &[]));
    let reserved = DrmXeVmBind {
        reserved: [0, 1],
        ..bind(vm, object)
    };
    assert!(denied(&mut session, DRM_IOCTL_XE_VM_BIND, &reserved, &[]));
}
