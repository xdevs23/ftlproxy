// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Virtual address mapping: `DRM_IOCTL_AMDGPU_GEM_VA`.

use ftlproxy_core::walk::{Backing, Binding, BoundObject, Visitor, Walk};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_VA_OP_CLEAR, AMDGPU_VA_OP_MAP, AMDGPU_VA_OP_REPLACE, AMDGPU_VA_OP_UNMAP,
    AMDGPU_VM_DELAY_UPDATE, AMDGPU_VM_MTYPE_CC, AMDGPU_VM_MTYPE_DEFAULT, AMDGPU_VM_MTYPE_MASK,
    AMDGPU_VM_MTYPE_NC, AMDGPU_VM_MTYPE_RW, AMDGPU_VM_MTYPE_UC, AMDGPU_VM_MTYPE_WC,
    AMDGPU_VM_PAGE_EXECUTABLE, AMDGPU_VM_PAGE_NOALLOC, AMDGPU_VM_PAGE_PRT, AMDGPU_VM_PAGE_READABLE,
    AMDGPU_VM_PAGE_WRITEABLE, DrmAmdgpuGemVa,
};

use crate::{Refusal, Use, report_bits_u32};

const KNOWN_VA_BIT_FLAGS: u32 = AMDGPU_VM_DELAY_UPDATE
    | AMDGPU_VM_PAGE_READABLE
    | AMDGPU_VM_PAGE_WRITEABLE
    | AMDGPU_VM_PAGE_EXECUTABLE
    | AMDGPU_VM_PAGE_PRT
    | AMDGPU_VM_PAGE_NOALLOC;

pub(crate) struct GemVa;

impl Walk for GemVa {
    type Struct = DrmAmdgpuGemVa;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuGemVa, v: &mut V) -> Result<(), V::Error> {
        v.file_vm()?;
        if s.map_size == 0 {
            return v.deny(&Refusal::MapSize);
        }
        if !matches!(
            s.operation,
            AMDGPU_VA_OP_MAP | AMDGPU_VA_OP_UNMAP | AMDGPU_VA_OP_CLEAR | AMDGPU_VA_OP_REPLACE
        ) {
            return v.deny(&Refusal::UnknownValue);
        }
        if s.flags & !(KNOWN_VA_BIT_FLAGS | AMDGPU_VM_MTYPE_MASK) != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        let mtype = s.flags & AMDGPU_VM_MTYPE_MASK;
        if !matches!(
            mtype,
            AMDGPU_VM_MTYPE_DEFAULT
                | AMDGPU_VM_MTYPE_NC
                | AMDGPU_VM_MTYPE_WC
                | AMDGPU_VM_MTYPE_CC
                | AMDGPU_VM_MTYPE_UC
                | AMDGPU_VM_MTYPE_RW
        ) {
            return v.deny(&Refusal::UnknownFlag);
        }
        v.uses(Use::VaOp(s.operation))?;
        report_bits_u32(v, s.flags & KNOWN_VA_BIT_FLAGS, Use::VaFlag)?;
        if mtype != AMDGPU_VM_MTYPE_DEFAULT {
            v.uses(Use::VaFlag(mtype))?;
        }
        v.reserved(&s.pad)?;
        v.scalar(&mut s.operation)?;
        v.scalar(&mut s.flags)?;
        v.scalar(&mut s.va_address)?;
        v.scalar(&mut s.offset_in_bo)?;
        v.scalar(&mut s.map_size)?;
        v.must_be_zero(&s.vm_timeline_point)?;
        v.must_be_zero(&s.vm_timeline_syncobj_out)?;
        v.must_be_zero(&s.num_syncobj_handles)?;
        v.must_be_zero(&s.input_fence_syncobj_handles)?;
        let binding = match s.operation {
            AMDGPU_VA_OP_MAP | AMDGPU_VA_OP_REPLACE if s.flags & AMDGPU_VM_PAGE_PRT != 0 => {
                if s.handle != 0 {
                    return v.deny(&Refusal::PrtHandle);
                }
                Binding::Map {
                    addr: s.va_address,
                    range: s.map_size,
                    backing: Backing::Null,
                    writable: false,
                }
            }
            AMDGPU_VA_OP_MAP | AMDGPU_VA_OP_REPLACE => {
                if s.handle == 0 {
                    return v.deny(&Refusal::NoObject);
                }
                Binding::Map {
                    addr: s.va_address,
                    range: s.map_size,
                    backing: Backing::Object {
                        offset: s.offset_in_bo,
                    },
                    writable: s.flags & AMDGPU_VM_PAGE_WRITEABLE != 0,
                }
            }
            AMDGPU_VA_OP_UNMAP if s.flags & AMDGPU_VM_PAGE_PRT == 0 && s.handle == 0 => {
                return v.deny(&Refusal::NoObject);
            }
            AMDGPU_VA_OP_CLEAR | AMDGPU_VA_OP_UNMAP => Binding::Unmap {
                addr: s.va_address,
                range: s.map_size,
            },
            _ => return v.deny(&Refusal::UnknownValue),
        };
        v.binds(BoundObject::Handle(&mut s.handle), binding)
    }
}
