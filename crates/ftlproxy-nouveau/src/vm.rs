// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The implicit VM of the file: `VM_INIT` and `VM_BIND`, after
//! `drivers/gpu/drm/nouveau/nouveau_uvmm.c` and `nouveau_job_init` in
//! `drivers/gpu/drm/nouveau/nouveau_sched.c`.

use ftlproxy_core::walk::{
    Backing, Binding, BoundObject, Dir, SubmittedWork, SyncArray, Visitor, VmRef, Walk,
};
use ftlproxy_uapi_nouveau::{
    DRM_NOUVEAU_VM_BIND_OP_MAP, DRM_NOUVEAU_VM_BIND_OP_UNMAP, DRM_NOUVEAU_VM_BIND_RUN_ASYNC,
    DRM_NOUVEAU_VM_BIND_SPARSE, DrmNouveauVmBind, DrmNouveauVmBindOp, DrmNouveauVmInit,
};
use ftlproxy_wire::Errno;

use crate::Refusal;
use crate::sync::{SyncSignal, SyncWait};

/// The bits of the flags of a bind operation that hold the kind of its page table entries, which
/// `nouveau_uvmm_bind_job_submit` in `drivers/gpu/drm/nouveau/nouveau_uvmm.c` hands to
/// `nouveau_uvmm_sm_map_prepare`.
const PTE_KIND_MASK: u32 = 0xff;

pub(crate) struct VmInit;

impl Walk for VmInit {
    type Struct = DrmNouveauVmInit;

    fn walk<V: Visitor>(s: &mut DrmNouveauVmInit, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.scalar(&mut s.kernel_managed_addr)?;
        v.scalar(&mut s.kernel_managed_size)
    }
}

pub(crate) struct VmBind;

impl Walk for VmBind {
    type Struct = DrmNouveauVmBind;

    fn walk<V: Visitor>(s: &mut DrmNouveauVmBind, v: &mut V) -> Result<(), V::Error> {
        if s.flags & !DRM_NOUVEAU_VM_BIND_RUN_ASYNC != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        let asynchronous = s.flags & DRM_NOUVEAU_VM_BIND_RUN_ASYNC != 0;
        if !asynchronous && (s.wait_count != 0 || s.sig_count != 0) {
            return v.deny(&Refusal::SyncsOfSynchronousBind);
        }
        v.file_vm()?;
        let bind = SubmittedWork::Bind {
            queue: None,
            completion: v.completion(VmRef::OfFile, Errno::EINVAL)?,
            empty: s.op_count == 0,
        };
        v.array::<BindOp>(&mut s.op_ptr, s.op_count, Dir::In)?;
        v.scalar(&mut s.op_count)?;
        v.scalar(&mut s.flags)?;
        if asynchronous {
            let waits = SyncArray {
                ptr: &mut s.wait_ptr,
                count: &mut s.wait_count,
            };
            let signals = SyncArray {
                ptr: &mut s.sig_ptr,
                count: &mut s.sig_count,
            };
            v.split_syncs::<SyncWait, SyncSignal>(waits, signals, bind)
        } else {
            v.scalar(&mut s.wait_ptr)?;
            v.scalar(&mut s.wait_count)?;
            v.scalar(&mut s.sig_ptr)?;
            v.scalar(&mut s.sig_count)
        }
    }
}

pub(crate) struct BindOp;

impl Walk for BindOp {
    type Struct = DrmNouveauVmBindOp;

    fn walk<V: Visitor>(s: &mut DrmNouveauVmBindOp, v: &mut V) -> Result<(), V::Error> {
        if !matches!(
            s.op,
            DRM_NOUVEAU_VM_BIND_OP_MAP | DRM_NOUVEAU_VM_BIND_OP_UNMAP
        ) {
            return v.deny(&Refusal::UnknownOperation);
        }
        if s.flags & !(DRM_NOUVEAU_VM_BIND_SPARSE | PTE_KIND_MASK) != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        v.scalar(&mut s.op)?;
        v.scalar(&mut s.flags)?;
        v.reserved(&s.pad)?;
        v.scalar(&mut s.addr)?;
        v.scalar(&mut s.bo_offset)?;
        v.scalar(&mut s.range)?;
        let binding = binding(s);
        if !matches!(binding, Binding::Map { .. }) && s.handle != 0 {
            v.replaced(&s.handle)?;
            s.handle = 0;
        }
        v.binds(BoundObject::Handle(&mut s.handle), binding)
    }
}

/// What the operation `s` does. Only a map that is not sparse maps an object: the kernel looks up
/// the handle of no other operation, by `nouveau_uvmm_bind_job_submit` in
/// `drivers/gpu/drm/nouveau/nouveau_uvmm.c`.
fn binding(s: &DrmNouveauVmBindOp) -> Binding {
    let (addr, range) = (s.addr, s.range);
    let sparse = s.flags & DRM_NOUVEAU_VM_BIND_SPARSE != 0;
    match s.op {
        DRM_NOUVEAU_VM_BIND_OP_MAP if sparse => Binding::Keep,
        DRM_NOUVEAU_VM_BIND_OP_MAP => Binding::Map {
            addr,
            range,
            backing: Backing::Object {
                offset: s.bo_offset,
            },
            writable: true,
        },
        _ => Binding::Unmap { addr, range },
    }
}
