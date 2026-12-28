// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! VMs: `VM_CREATE`, `VM_DESTROY`, `VM_BIND`, `VM_GET_PROPERTY`, `VM_QUERY_MEM_RANGE_ATTRS` and
//! `MADVISE`, after `drivers/gpu/drm/xe/xe_vm.c` and `xe_vm_madvise.c` of Linux 7.2.9.

use core::num::NonZeroU32;

use ftlproxy_core::walk::{
    Backing, Binding, BoundObject, CallerSpan, Completion, Dir, Fit, MemoryObject, Name, Report,
    SubmittedWork, SyncArray, Visitor, VmRef, Walk,
};
use ftlproxy_uapi_xe::{
    DRM_XE_MAX_SYNCS, DRM_XE_MEM_RANGE_ATTR_ATOMIC, DRM_XE_MEM_RANGE_ATTR_PAT,
    DRM_XE_MEM_RANGE_ATTR_PREFERRED_LOC, DRM_XE_VM_BIND_FLAG_CHECK_PXP,
    DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR, DRM_XE_VM_BIND_FLAG_DECOMPRESS,
    DRM_XE_VM_BIND_FLAG_DUMPABLE, DRM_XE_VM_BIND_FLAG_IMMEDIATE,
    DRM_XE_VM_BIND_FLAG_MADVISE_AUTORESET, DRM_XE_VM_BIND_FLAG_NULL, DRM_XE_VM_BIND_FLAG_READONLY,
    DRM_XE_VM_BIND_OP_MAP, DRM_XE_VM_BIND_OP_MAP_USERPTR, DRM_XE_VM_BIND_OP_PREFETCH,
    DRM_XE_VM_BIND_OP_UNMAP, DRM_XE_VM_BIND_OP_UNMAP_ALL, DRM_XE_VM_CREATE_FLAG_FAULT_MODE,
    DRM_XE_VM_CREATE_FLAG_LR_MODE, DRM_XE_VM_CREATE_FLAG_NO_VM_OVERCOMMIT,
    DRM_XE_VM_CREATE_FLAG_SCRATCH_PAGE, DRM_XE_VM_GET_PROPERTY_FAULTS,
    DRM_XE_VMA_ATTR_PURGEABLE_STATE, DrmXeMadvise, DrmXeMadviseBindgenTy1BindgenTy1,
    DrmXeMadviseBindgenTy1BindgenTy2, DrmXeMadviseBindgenTy1BindgenTy4, DrmXeMemRangeAttr,
    DrmXeVmBind, DrmXeVmBindOp, DrmXeVmCreate, DrmXeVmDestroy, DrmXeVmGetProperty,
    DrmXeVmQueryMemRangeAttr,
};
use ftlproxy_wire::Errno;

use crate::sync::Sync;
use crate::{Refusal, Use, flags};

pub(crate) struct VmCreate;

impl Walk for VmCreate {
    type Struct = DrmXeVmCreate;

    fn walk<V: Visitor>(s: &mut DrmXeVmCreate, v: &mut V) -> Result<(), V::Error> {
        v.must_be_zero(&s.extensions)?;
        let known = DRM_XE_VM_CREATE_FLAG_SCRATCH_PAGE
            | DRM_XE_VM_CREATE_FLAG_LR_MODE
            | DRM_XE_VM_CREATE_FLAG_FAULT_MODE
            | DRM_XE_VM_CREATE_FLAG_NO_VM_OVERCOMMIT;
        flags(v, &mut s.flags, known, Use::VmCreateFlag)?;
        let completion = if s.flags & DRM_XE_VM_CREATE_FLAG_LR_MODE == 0 {
            Completion::Syncobj
        } else {
            Completion::UserFence
        };
        v.names(&mut s.vm_id, Name::NewVm { completion })?;
        v.reserved(&s.reserved)
    }
}

pub(crate) struct VmDestroy;

impl Walk for VmDestroy {
    type Struct = DrmXeVmDestroy;

    fn walk<V: Visitor>(s: &mut DrmXeVmDestroy, v: &mut V) -> Result<(), V::Error> {
        v.names(
            &mut s.vm_id,
            Name::ClosedVm {
                unknown: Errno::ENOENT,
            },
        )?;
        v.reserved(&s.pad)?;
        v.reserved(&s.reserved)
    }
}

pub(crate) struct VmBind;

impl Walk for VmBind {
    type Struct = DrmXeVmBind;

    fn walk<V: Visitor>(s: &mut DrmXeVmBind, v: &mut V) -> Result<(), V::Error> {
        v.must_be_zero(&s.extensions)?;
        let completion = v.completion(VmRef::Created(s.vm_id), Errno::EINVAL)?;
        v.names(
            &mut s.vm_id,
            Name::Vm {
                unknown: Errno::EINVAL,
            },
        )?;
        let bind = SubmittedWork::Bind {
            queue: (s.exec_queue_id != 0).then_some(s.exec_queue_id),
            completion,
            empty: s.num_binds == 0,
        };
        if s.exec_queue_id == 0 {
            v.scalar(&mut s.exec_queue_id)?;
        } else {
            v.names(
                &mut s.exec_queue_id,
                Name::Queue {
                    unknown: Errno::ENOENT,
                },
            )?;
        }
        v.reserved(&s.pad)?;
        match s.num_binds {
            0 => {}
            1 => v.inline::<BindOp>(zerocopy::transmute_mut!(&mut s.anon_1))?,
            count => {
                let [vector, ..] = &mut s.anon_1.bindgen_union_field;
                v.array::<BindOp>(vector, count, Dir::In)?;
            }
        }
        v.scalar(&mut s.num_binds)?;
        v.reserved(&s.pad2)?;
        if s.num_syncs > DRM_XE_MAX_SYNCS {
            return v.deny(&Refusal::TooManySyncs);
        }
        v.syncs::<Sync>(
            SyncArray {
                ptr: &mut s.syncs,
                count: &mut s.num_syncs,
            },
            bind,
        )?;
        v.reserved(&s.reserved)
    }
}

struct BindOp;

impl Walk for BindOp {
    type Struct = DrmXeVmBindOp;

    fn walk<V: Visitor>(s: &mut DrmXeVmBindOp, v: &mut V) -> Result<(), V::Error> {
        v.must_be_zero(&s.extensions)?;
        v.scalar(&mut s.pat_index)?;
        v.reserved(&s.pad)?;
        let [offset] = &mut s.anon_1.bindgen_union_field;
        v.scalar(offset)?;
        v.scalar(&mut s.range)?;
        v.scalar(&mut s.addr)?;
        if s.op > DRM_XE_VM_BIND_OP_PREFETCH {
            return v.deny(&Refusal::UnknownValue);
        }
        v.uses(Use::VmBindOperation(s.op))?;
        v.scalar(&mut s.op)?;
        let known = DRM_XE_VM_BIND_FLAG_READONLY
            | DRM_XE_VM_BIND_FLAG_IMMEDIATE
            | DRM_XE_VM_BIND_FLAG_NULL
            | DRM_XE_VM_BIND_FLAG_DUMPABLE
            | DRM_XE_VM_BIND_FLAG_CHECK_PXP
            | DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR
            | DRM_XE_VM_BIND_FLAG_MADVISE_AUTORESET
            | DRM_XE_VM_BIND_FLAG_DECOMPRESS;
        flags(v, &mut s.flags, known, Use::VmBindFlag)?;
        v.scalar(&mut s.prefetch_mem_region_instance)?;
        v.reserved(&s.pad2)?;
        v.reserved(&s.reserved)?;
        let mirror = s.op == DRM_XE_VM_BIND_OP_MAP
            && s.flags & DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR != 0
            && s.flags & (DRM_XE_VM_BIND_FLAG_NULL | DRM_XE_VM_BIND_FLAG_DECOMPRESS) == 0;
        let memory_object = if s.op == DRM_XE_VM_BIND_OP_MAP_USERPTR || mirror {
            map_memory_object(s, v)?
        } else {
            None
        };
        let binding = binding(s);
        match memory_object {
            Some(object) => v.binds(BoundObject::Memory(object), binding),
            None => v.binds(BoundObject::Handle(&mut s.obj), binding),
        }
    }
}

fn map_memory_object<V: Visitor>(
    s: &mut DrmXeVmBindOp,
    v: &mut V,
) -> Result<Option<NonZeroU32>, V::Error> {
    let [offset] = &mut s.anon_1.bindgen_union_field;
    let mirror = s.op == DRM_XE_VM_BIND_OP_MAP;
    let map_only = DRM_XE_VM_BIND_FLAG_NULL
        | DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR
        | DRM_XE_VM_BIND_FLAG_DECOMPRESS;
    let refused = |v: &mut V, rule| v.deny(rule).map(|()| None);
    if s.obj != 0 {
        return refused(v, &Refusal::UserMemoryObject);
    }
    if mirror {
        v.must_be_zero(offset)?;
    } else if s.flags & map_only != 0 {
        return refused(v, &Refusal::UserMemoryFlag);
    }
    let memory = CallerSpan {
        addr: if mirror { s.addr } else { *offset },
        len: s.range,
        writable: s.flags & DRM_XE_VM_BIND_FLAG_READONLY == 0,
    };
    let Some(MemoryObject {
        object,
        offset: in_object,
    }) = v.memory_object(memory)?
    else {
        return Ok(None);
    };
    if mirror {
        v.replaced(&s.flags)?;
        s.flags &= !(DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR | DRM_XE_VM_BIND_FLAG_MADVISE_AUTORESET);
    } else {
        v.replaced(&s.op)?;
        s.op = DRM_XE_VM_BIND_OP_MAP;
    }
    v.replaced(&s.obj)?;
    v.replaced(offset)?;
    (s.obj, *offset) = (object.get(), in_object);
    Ok(Some(object))
}

fn binding(s: &DrmXeVmBindOp) -> Binding {
    let [offset] = s.anon_1.bindgen_union_field;
    let (addr, range) = (s.addr, s.range);
    let writable = s.flags & DRM_XE_VM_BIND_FLAG_READONLY == 0;
    let map = |backing| Binding::Map {
        addr,
        range,
        backing,
        writable,
    };
    match s.op {
        DRM_XE_VM_BIND_OP_MAP if s.flags & DRM_XE_VM_BIND_FLAG_NULL != 0 => map(Backing::Null),
        DRM_XE_VM_BIND_OP_MAP if s.flags & DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR != 0 => {
            map(Backing::Memory { addr })
        }
        DRM_XE_VM_BIND_OP_MAP => map(Backing::Object { offset }),
        DRM_XE_VM_BIND_OP_MAP_USERPTR => map(Backing::Memory { addr: offset }),
        DRM_XE_VM_BIND_OP_UNMAP => Binding::Unmap { addr, range },
        DRM_XE_VM_BIND_OP_UNMAP_ALL => Binding::UnmapAll,
        _ => Binding::Keep,
    }
}

pub(crate) struct VmGetProperty;

impl Walk for VmGetProperty {
    type Struct = DrmXeVmGetProperty;

    fn walk<V: Visitor>(s: &mut DrmXeVmGetProperty, v: &mut V) -> Result<(), V::Error> {
        v.must_be_zero(&s.extensions)?;
        v.names(
            &mut s.vm_id,
            Name::VmAttributes {
                unknown: Errno::ENOENT,
            },
        )?;
        if s.property != DRM_XE_VM_GET_PROPERTY_FAULTS {
            return v.deny(&Refusal::UnknownValue);
        }
        v.scalar(&mut s.property)?;
        let [data] = &mut s.anon_1.bindgen_union_field;
        v.reported_out(data, &mut s.size, Report::bytes(Fit::AtMost))?;
        v.reserved(&s.pad)?;
        v.reserved(&s.reserved)
    }
}

pub(crate) struct VmQueryMemRangeAttrs;

impl Walk for VmQueryMemRangeAttrs {
    type Struct = DrmXeVmQueryMemRangeAttr;

    fn walk<V: Visitor>(s: &mut DrmXeVmQueryMemRangeAttr, v: &mut V) -> Result<(), V::Error> {
        let report = Report::elements::<DrmXeMemRangeAttr>(Fit::AtMost);
        v.must_be_zero(&s.extensions)?;
        v.names(
            &mut s.vm_id,
            Name::VmAttributes {
                unknown: Errno::EINVAL,
            },
        )?;
        v.scalar(&mut s.start)?;
        v.scalar(&mut s.range)?;
        let ranges = s.num_mem_ranges;
        if ranges != 0 && s.sizeof_mem_range_attr != u64::from(report.unit) {
            return v.deny(&Refusal::ElementSize);
        }
        v.reported_out(&mut s.vector_of_mem_attr, &mut s.num_mem_ranges, report)?;
        if ranges != 0 && s.num_mem_ranges == 0 {
            s.sizeof_mem_range_attr = 0;
        }
        v.scalar(&mut s.sizeof_mem_range_attr)?;
        v.reserved(&s.reserved)
    }
}

pub(crate) struct Madvise;

impl Walk for Madvise {
    type Struct = DrmXeMadvise;

    fn walk<V: Visitor>(s: &mut DrmXeMadvise, v: &mut V) -> Result<(), V::Error> {
        v.must_be_zero(&s.extensions)?;
        v.scalar(&mut s.start)?;
        v.scalar(&mut s.range)?;
        v.names(
            &mut s.vm_id,
            Name::VmAttributes {
                unknown: Errno::EINVAL,
            },
        )?;
        if s.type_ > DRM_XE_VMA_ATTR_PURGEABLE_STATE {
            return v.deny(&Refusal::UnknownValue);
        }
        v.mutates_session();
        v.uses(Use::MadviseAttribute(s.type_))?;
        v.scalar(&mut s.type_)?;
        match s.type_ {
            DRM_XE_MEM_RANGE_ATTR_PREFERRED_LOC => {
                let location: &mut DrmXeMadviseBindgenTy1BindgenTy1 =
                    zerocopy::transmute_mut!(&mut s.anon_1);
                if location.devmem_fd.cast_signed() > 0 {
                    return v.deny(&Refusal::FileDescriptor);
                }
                v.scalar(&mut location.devmem_fd)?;
                v.scalar(&mut location.migration_policy)?;
                v.scalar(&mut location.region_instance)?;
                v.reserved(&location.reserved)
            }
            DRM_XE_MEM_RANGE_ATTR_ATOMIC | DRM_XE_MEM_RANGE_ATTR_PAT => {
                let value: &mut DrmXeMadviseBindgenTy1BindgenTy2 =
                    zerocopy::transmute_mut!(&mut s.anon_1);
                v.scalar(&mut value.val)?;
                v.reserved(&value.pad)?;
                v.reserved(&value.reserved)
            }
            _ => {
                let purge: &mut DrmXeMadviseBindgenTy1BindgenTy4 =
                    zerocopy::transmute_mut!(&mut s.anon_1);
                v.scalar(&mut purge.val)?;
                v.reserved(&purge.pad)?;
                v.must_be_zero(&purge.retained_ptr)
            }
        }?;
        v.reserved(&s.reserved)
    }
}
