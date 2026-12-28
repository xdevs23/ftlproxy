// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::walk::{Backing, Binding, Completion, Dir, SubmittedWork};
use ftlproxy_uapi_nouveau::{
    DRM_NOUVEAU_VM_BIND_OP_MAP, DRM_NOUVEAU_VM_BIND_OP_UNMAP, DRM_NOUVEAU_VM_BIND_RUN_ASYNC,
    DRM_NOUVEAU_VM_BIND_SPARSE, DrmNouveauVmBind, DrmNouveauVmBindOp, DrmNouveauVmInit,
};
use ftlproxy_wire::Errno;

use super::{Recorder, Seen, refusal, walked, walked_by};
use crate::Refusal;
use crate::vm::{BindOp, VmBind, VmInit};

const ADDR: u64 = 0x20_0000;
const RANGE: u64 = 0x3000;

fn bind(op_count: u32, flags: u32, wait_count: u32, sig_count: u32) -> DrmNouveauVmBind {
    DrmNouveauVmBind {
        op_count,
        flags,
        wait_count,
        sig_count,
        ..Default::default()
    }
}

fn op(op: u32, flags: u32, handle: u32) -> DrmNouveauVmBindOp {
    DrmNouveauVmBindOp {
        op,
        flags,
        handle,
        addr: ADDR,
        bo_offset: 0x1000,
        range: RANGE,
        ..Default::default()
    }
}

fn op_fields() -> [Seen; 6] {
    [
        Seen::Scalar,
        Seen::Scalar,
        Seen::Reserved,
        Seen::Scalar,
        Seen::Scalar,
        Seen::Scalar,
    ]
}

fn syncobj_vm() -> Recorder {
    Recorder {
        vm_completion: Some(Completion::Syncobj),
        ..Recorder::default()
    }
}

#[test]
fn initializing_the_vm_changes_the_session_of_the_file() {
    assert_eq!(
        walked::<VmInit>(DrmNouveauVmInit::default()),
        [Seen::MutatesSession, Seen::Scalar, Seen::Scalar]
    );
}

#[test]
fn an_asynchronous_bind_runs_on_the_default_queue_of_the_vm_of_the_file() {
    let seen = walked_by::<VmBind>(syncobj_vm(), bind(2, DRM_NOUVEAU_VM_BIND_RUN_ASYNC, 1, 1));
    let work = SubmittedWork::Bind {
        queue: None,
        completion: Some(Completion::Syncobj),
        empty: false,
    };
    assert_eq!(
        seen,
        [
            Seen::FileVm,
            Seen::Array(2, Dir::In),
            Seen::Scalar,
            Seen::Scalar,
            Seen::SplitSyncs {
                waits: 1,
                signals: 1,
                work
            },
        ]
    );
    let empty = walked_by::<VmBind>(syncobj_vm(), bind(0, DRM_NOUVEAU_VM_BIND_RUN_ASYNC, 0, 1));
    let work = SubmittedWork::Bind {
        queue: None,
        completion: Some(Completion::Syncobj),
        empty: true,
    };
    let syncs = Seen::SplitSyncs {
        waits: 0,
        signals: 1,
        work,
    };
    assert_eq!(empty.last(), Some(&syncs));
}

#[test]
fn a_synchronous_bind_has_no_syncs_as_nouveau_requires() {
    let seen = walked::<VmBind>(bind(1, 0, 0, 0));
    assert_eq!(seen[..2], [Seen::FileVm, Seen::Array(1, Dir::In)]);
    assert_eq!(seen[2..], [const { Seen::Scalar }; 6]);
    for (wait_count, sig_count) in [(1, 0), (0, 1)] {
        assert_eq!(
            refusal::<VmBind>(bind(1, 0, wait_count, sig_count)),
            (Refusal::SyncsOfSynchronousBind, Errno::EINVAL)
        );
    }
    assert_eq!(
        refusal::<VmBind>(bind(1, 2, 0, 0)),
        (Refusal::UnknownFlag, Errno::EINVAL)
    );
}

#[test]
fn a_map_binds_its_object_with_the_kind_of_its_page_table_entries() {
    let seen = walked::<BindOp>(op(DRM_NOUVEAU_VM_BIND_OP_MAP, 0xfe, 7));
    let map = Binding::Map {
        addr: ADDR,
        range: RANGE,
        backing: Backing::Object { offset: 0x1000 },
        writable: true,
    };
    assert_eq!(seen[..6], op_fields());
    assert_eq!(seen[6..], [Seen::Binds(7, map)]);
}

#[test]
fn an_operation_without_an_object_drops_the_handle_that_nouveau_ignores() {
    let sparse = DRM_NOUVEAU_VM_BIND_SPARSE;
    let unmap = Binding::Unmap {
        addr: ADDR,
        range: RANGE,
    };
    for (op, flags, binding) in [
        (DRM_NOUVEAU_VM_BIND_OP_MAP, sparse, Binding::Keep),
        (DRM_NOUVEAU_VM_BIND_OP_UNMAP, 0, unmap),
        (DRM_NOUVEAU_VM_BIND_OP_UNMAP, sparse, unmap),
    ] {
        let without = walked::<BindOp>(self::op(op, flags, 0));
        assert_eq!(without[6..], [Seen::Binds(0, binding)]);
        let with = walked::<BindOp>(self::op(op, flags, 9));
        let replaced = Seen::Replaced(9u32.to_ne_bytes().to_vec());
        assert_eq!(with[6..], [replaced, Seen::Binds(0, binding)]);
    }
}

#[test]
fn an_unknown_operation_or_flag_is_refused() {
    assert_eq!(
        refusal::<BindOp>(op(2, 0, 7)),
        (Refusal::UnknownOperation, Errno::EINVAL)
    );
    assert_eq!(
        refusal::<BindOp>(op(DRM_NOUVEAU_VM_BIND_OP_MAP, 1 << 9, 7)),
        (Refusal::UnknownFlag, Errno::EINVAL)
    );
}
