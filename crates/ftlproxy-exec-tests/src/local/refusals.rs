// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_executor::{CallError, Session};
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::{Errno, SessionId};
use zerocopy::IntoBytes;

use super::{
    LocalSession, SIZE, bind, call, call_for_effect, create, create_vm, create_vm_with_bind_queue,
    list, no_extensions, session, session_on_node,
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
    let vm = create_vm_with_bind_queue(&mut session);
    call_for_effect(&mut session, DRM_IOCTL_XE_VM_BIND, &bind(vm, object), &[]).unwrap();
    assert_eq!(node.state().bound, [FIRST_HANDLE]);
}

#[test]
fn a_session_refuses_set_unused_fields_by_itself() {
    let (_, mut session) = session();
    let object = create(&mut session);
    let vm = create_vm_with_bind_queue(&mut session);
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

mod return_budget {
    use std::ffi::c_void;
    use std::num::NonZeroU64;
    use std::os::fd::{BorrowedFd, OwnedFd};
    use std::os::unix::thread::RawPthread;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ftlproxy_core::character::FileRegistry;
    use ftlproxy_core::driver::Condition;
    use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
    use ftlproxy_core::walk::{Dir, Feature, Ioctl, Operation, Registry, Visitor, Walk};
    use ftlproxy_exec_local::{LocalSession, NodeFile, SessionTables};
    use ftlproxy_executor::{CallError, Session, discard_events};
    use ftlproxy_host_driver::bind::{BindCompletion, MemoryBindError, MemoryBinder};
    use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
    use ftlproxy_host_driver::region::RegionSizeError;
    use ftlproxy_host_driver::{
        DeviceFile, FileCall, HostDriver, Mapped, Node, SessionCall, UserFenceWait, page_size,
    };
    use ftlproxy_log::CountedEngine;
    use ftlproxy_uapi::iowr;
    use ftlproxy_wire::{Errno, SessionId, segment};
    use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

    const OUT_NR: u8 = 0x42;
    const OUT_CMD: u32 = iowr::<TwoOutBlobs>(b'd', OUT_NR);

    #[derive(Clone, Copy, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
    #[repr(C)]
    struct TwoOutBlobs {
        first_ptr: u64,
        first_len: u32,
        second_len: u32,
        second_ptr: u64,
    }

    struct TwoOutBlobsWalk;

    impl Walk for TwoOutBlobsWalk {
        type Struct = TwoOutBlobs;

        fn walk<V: Visitor>(s: &mut TwoOutBlobs, v: &mut V) -> Result<(), V::Error> {
            v.blob(&mut s.first_ptr, s.first_len, Dir::Out)?;
            v.scalar(&mut s.first_len)?;
            v.scalar(&mut s.second_len)?;
            v.blob(&mut s.second_ptr, s.second_len, Dir::Out)
        }
    }

    #[derive(Clone, Copy)]
    struct OutVendor;

    impl FileRegistry for OutVendor {}

    impl Registry for OutVendor {
        fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
            (nr == u32::from(OUT_NR)).then(Ioctl::new::<TwoOutBlobsWalk, OUT_CMD>)
        }
    }

    impl Policy for OutVendor {
        fn check_use(&self, _: &dyn Feature) -> Result<(), UseDenied> {
            Ok(())
        }

        fn host_rewrite(&self, _: Operation) -> Option<HostRewrite> {
            None
        }
    }

    impl HostDriver for OutVendor {
        fn mmap_offset(&self, _: &dyn Node, _: u32) -> Result<u64, Errno> {
            Err(Errno::EOPNOTSUPP)
        }

        fn bind_completion(&self, _: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno> {
            Err(Errno::EOPNOTSUPP)
        }

        fn sweep(&self, _: &mut SessionCall<'_>) {}

        fn copy_engine(
            &self,
            _: &Arc<dyn Node>,
        ) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
            Ok(None)
        }

        fn memory_binder(
            &self,
            _: &Arc<dyn Node>,
        ) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
            Err(MemoryBindError::NoCoherentMapping)
        }

        fn shared_region_size(
            &self,
            _: &mut FileCall<'_>,
        ) -> Result<Option<NonZeroU64>, RegionSizeError> {
            Ok(None)
        }

        fn user_fence_wait(
            &self,
            _: u64,
            _: Condition,
            _: Option<u32>,
        ) -> Result<Arc<dyn UserFenceWait>, Errno> {
            Err(Errno::EOPNOTSUPP)
        }

        fn counted_engine(&self, name: &str) -> CountedEngine {
            CountedEngine::Unknown(name.to_owned())
        }

        fn queue_banned(&self, _: &dyn Node, _: u32) -> Result<bool, Errno> {
            Err(Errno::EOPNOTSUPP)
        }
    }

    #[derive(Default)]
    struct CountingNode {
        ioctls: AtomicUsize,
    }

    impl DeviceFile for CountingNode {
        unsafe fn ioctl(&self, _: u32, _: *mut c_void) -> Result<(), Errno> {
            assert!(self.ioctls.fetch_add(1, Ordering::AcqRel) < usize::MAX);
            Ok(())
        }
    }

    impl Node for CountingNode {
        fn map(&self, _: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
            Err(Errno::EOPNOTSUPP)
        }

        fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
            Ok(())
        }

        fn handle_to_fd(&self, _: u32) -> Result<OwnedFd, Errno> {
            Err(Errno::EOPNOTSUPP)
        }

        fn fd_to_handle(&self, _: BorrowedFd<'_>) -> Result<u32, Errno> {
            Err(Errno::EOPNOTSUPP)
        }

        fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
            Err(Errno::EOPNOTSUPP)
        }
    }

    #[test]
    fn dir_out_allocations_exceeding_reply_budget_or_wire_ceiling_are_rejected_before_ioctl() {
        let node = Arc::new(CountingNode::default());
        let file = Arc::new(tempfile::tempfile().unwrap());
        let mut session = LocalSession::new(
            SessionId(1),
            OutVendor,
            NodeFile {
                node: node.clone(),
                file,
            },
            discard_events(),
            None,
            page_size(),
            SessionTables::default(),
        )
        .unwrap();

        let nr = u32::from(OUT_NR);
        let huge = TwoOutBlobs {
            first_len: u32::MAX,
            ..Default::default()
        };
        assert!(matches!(
            session.call(nr, huge.as_bytes(), &[]),
            Err(CallError::Refused(Errno::EINVAL))
        ));
        assert_eq!(node.ioctls.load(Ordering::Acquire), 0);

        let over_budget = TwoOutBlobs {
            first_len: 128,
            ..Default::default()
        };
        assert!(matches!(
            session.call_bounded(nr, over_budget.as_bytes(), &[], 64),
            Err(CallError::Refused(Errno::EINVAL))
        ));
        assert_eq!(node.ioctls.load(Ordering::Acquire), 0);

        let cumulative_over = TwoOutBlobs {
            first_len: 32,
            second_len: 32,
            ..Default::default()
        };
        let exact = u32::try_from(segment::encoded_len(32) + segment::encoded_len(32)).unwrap();
        assert!(matches!(
            session.call_bounded(nr, cumulative_over.as_bytes(), &[], exact - 1),
            Err(CallError::Refused(Errno::EINVAL))
        ));
        assert_eq!(node.ioctls.load(Ordering::Acquire), 0);

        let executed = session
            .call_bounded(nr, cumulative_over.as_bytes(), &[], exact)
            .unwrap();
        assert_eq!(node.ioctls.load(Ordering::Acquire), 1);
        assert_eq!(executed.called.result.unwrap().len(), exact as usize);
    }
}
