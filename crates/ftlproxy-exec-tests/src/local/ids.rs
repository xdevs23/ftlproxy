// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_executor::{CallError, Session};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use zerocopy::IntoBytes;

use super::{bind, call, create, create_vm, create_vm_with_bind_queue, session};
use crate::fake::FIRST_HANDLE;

fn bound_object(bind: &DrmXeVmBind) -> u32 {
    let op: DrmXeVmBindOp = zerocopy::transmute!(bind.anon_1);
    op.obj
}

#[test]
fn objects_cross_by_their_ids_and_reach_the_kernel_by_their_handles() {
    let (node, mut session) = session();
    assert_eq!((create(&mut session), create(&mut session)), (1, 2));
    let vm = create_vm_with_bind_queue(&mut session);
    let bound = call(&mut session, DRM_IOCTL_XE_VM_BIND, &bind(vm, 2), &[]).unwrap();
    assert_eq!(
        bound_object(&bound),
        2,
        "the reply names the object by its id"
    );
    assert_eq!(node.state().bound, [FIRST_HANDLE + 1]);
}

#[test]
fn the_id_of_a_closed_object_names_nothing() {
    let (node, mut session) = session();
    let object = create(&mut session);
    let close = GemCloseArgs {
        handle: object,
        pad: 0,
    };
    let closed = call(&mut session, DRM_IOCTL_GEM_CLOSE, &close, &[]).unwrap();
    assert_eq!(closed.handle, object);
    assert_eq!(node.state().closed, [FIRST_HANDLE]);
    let vm = create_vm(&mut session, 0);
    for (cmd, args, expected) in [
        (
            DRM_IOCTL_GEM_CLOSE,
            close.as_bytes().to_vec(),
            Errno::EINVAL,
        ),
        (
            DRM_IOCTL_XE_VM_BIND,
            bind(vm, object).as_bytes().to_vec(),
            Errno::ENOENT,
        ),
    ] {
        assert!(matches!(
            session.call(ftlproxy_uapi::ioc_nr(cmd), &args, &[]),
            Err(CallError::Refused(errno)) if errno == expected
        ));
    }
    assert_eq!(
        create(&mut session),
        object + 1,
        "ids are never given twice"
    );
}

#[test]
fn a_vm_id_that_the_kernel_gives_twice_loses_the_session() {
    let (node, mut session) = session();
    let vm = create_vm(&mut session, 0);
    node.state().last = vm - 1;
    let create = DrmXeVmCreate::default();
    assert!(matches!(
        session.call(
            ftlproxy_uapi::ioc_nr(DRM_IOCTL_XE_VM_CREATE),
            create.as_bytes(),
            &[]
        ),
        Err(CallError::Lost)
    ));
    assert!(matches!(
        session.call(
            ftlproxy_uapi::ioc_nr(DRM_IOCTL_XE_VM_BIND),
            bind(vm, 0).as_bytes(),
            &[]
        ),
        Err(CallError::Lost)
    ));
}
