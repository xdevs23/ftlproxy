// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_executor::InProcessSession;
use ftlproxy_uapi_xe::{
    DRM_XE_VM_BIND_OP_MAP, DRM_XE_VM_CREATE_FLAG_LR_MODE, DrmXeVmCreate, DrmXeVmDestroy,
};
use ftlproxy_wire::Errno;
use ftlproxy_xe::nr::{VM_CREATE, VM_DESTROY};

use super::{PAGE, bind, call, call_for_effect, create, default_bind_queue, session, vm};

fn user_fence_vm(session: &mut dyn InProcessSession) -> u32 {
    let create = DrmXeVmCreate {
        flags: DRM_XE_VM_CREATE_FLAG_LR_MODE,
        ..Default::default()
    };
    call(session, VM_CREATE, &create, &[]).unwrap().vm_id
}

#[test]
fn a_bind_on_the_default_bind_queue_of_a_vm_runs_once_the_queue_is_requested() {
    let mut session = session();
    let object = create(&mut *session, PAGE).unwrap();
    let vm = vm(&mut *session);
    let map = DRM_XE_VM_BIND_OP_MAP;
    assert_eq!(
        bind(&mut *session, vm, map, object, 0, PAGE),
        Err(Errno::EINVAL)
    );

    let bind_queue = default_bind_queue(&mut *session, vm);
    assert!(bind_queue.is_ok(), "{bind_queue:?}");
    assert_eq!(bind(&mut *session, vm, map, object, 0, PAGE), Ok(()));
}

#[test]
fn the_default_bind_queue_of_a_vm_is_the_same_for_every_request_and_differs_between_vms() {
    let mut session = session();
    let (one, two) = (vm(&mut *session), vm(&mut *session));
    let queue = default_bind_queue(&mut *session, one).unwrap();
    assert_eq!(default_bind_queue(&mut *session, one), Ok(queue));
    let other = default_bind_queue(&mut *session, two).unwrap();
    assert_ne!(other, queue);
}

#[test]
fn a_request_for_the_default_bind_queue_of_a_vm_that_the_session_does_not_have_fails_with_enoent() {
    let mut session = session();
    let vm = vm(&mut *session);
    assert_eq!(
        default_bind_queue(&mut *session, vm + 1),
        Err(Errno::ENOENT)
    );

    let destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    call_for_effect(&mut *session, VM_DESTROY, &destroy, &[]).unwrap();
    assert_eq!(default_bind_queue(&mut *session, vm), Err(Errno::ENOENT));
}

#[test]
fn a_vm_where_work_writes_user_fences_does_not_have_a_default_bind_queue_and_binds_without_it() {
    let mut session = session();
    let object = create(&mut *session, PAGE).unwrap();
    let vm = user_fence_vm(&mut *session);
    assert_eq!(default_bind_queue(&mut *session, vm), Err(Errno::EINVAL));
    let map = DRM_XE_VM_BIND_OP_MAP;
    assert_eq!(bind(&mut *session, vm, map, object, 0, PAGE), Ok(()));
}
