// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_host_driver::bind::{GuestRamObjects, RewrittenBind};
use ftlproxy_host_driver::page_size;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_VA_OP_CLEAR, AMDGPU_VA_OP_MAP, AMDGPU_VA_OP_REPLACE, AMDGPU_VA_OP_UNMAP,
    AMDGPU_VM_MTYPE_DEFAULT, AMDGPU_VM_MTYPE_MASK, AMDGPU_VM_PAGE_EXECUTABLE,
    AMDGPU_VM_PAGE_NOALLOC, AMDGPU_VM_PAGE_PRT, AMDGPU_VM_PAGE_READABLE, AMDGPU_VM_PAGE_WRITEABLE,
    DrmAmdgpuGemVa,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ObjectId;
use zerocopy::FromBytes;

pub(crate) fn rewrite(
    args: &[u8],
    segments: &[u8],
    objects: &mut dyn GuestRamObjects,
) -> Result<RewrittenBind, Errno> {
    let va = DrmAmdgpuGemVa::read_from_bytes(args).map_err(|_| Errno::EINVAL)?;
    if va.map_size == 0 {
        return Err(Errno::EINVAL);
    }
    let end = va
        .va_address
        .checked_add(va.map_size)
        .ok_or(Errno::EINVAL)?;
    let guest_id = ObjectId::new(va.handle).filter(|&id| objects.is_in_guest_ram(id));
    match (va.operation, guest_id) {
        (AMDGPU_VA_OP_MAP | AMDGPU_VA_OP_REPLACE, Some(id)) => {
            let (read_only, executable) = validate_guest_map(&va)?;
            if va.operation == AMDGPU_VA_OP_REPLACE {
                objects.unmap(va.va_address..end);
            }
            drop(objects.map_pages(
                id,
                va.offset_in_bo,
                va.map_size,
                va.va_address,
                read_only,
                executable,
            )?);
            objects.finish_operation()?;
            Ok(RewrittenBind::MemoryOnly {
                args: args.to_vec(),
            })
        }
        (AMDGPU_VA_OP_UNMAP | AMDGPU_VA_OP_CLEAR, Some(_)) => {
            objects.unmap(va.va_address..end);
            objects.finish_operation()?;
            Ok(RewrittenBind::MemoryOnly {
                args: args.to_vec(),
            })
        }
        (AMDGPU_VA_OP_CLEAR | AMDGPU_VA_OP_REPLACE, None) => {
            objects.unmap(va.va_address..end);
            objects.finish_operation()?;
            Ok(RewrittenBind::Ioctl {
                args: args.to_vec(),
                segments: segments.to_vec(),
            })
        }
        (AMDGPU_VA_OP_MAP | AMDGPU_VA_OP_UNMAP, None) => {
            objects.finish_operation()?;
            Ok(RewrittenBind::Ioctl {
                args: args.to_vec(),
                segments: segments.to_vec(),
            })
        }
        _ => Err(Errno::EINVAL),
    }
}

fn validate_guest_map(va: &DrmAmdgpuGemVa) -> Result<(bool, bool), Errno> {
    let page = page_size().get();
    if !va.va_address.is_multiple_of(page)
        || !va.offset_in_bo.is_multiple_of(page)
        || !va.map_size.is_multiple_of(page)
    {
        return Err(Errno::EINVAL);
    }
    if va.flags & (AMDGPU_VM_PAGE_PRT | AMDGPU_VM_PAGE_NOALLOC) != 0 {
        return Err(Errno::EINVAL);
    }
    if va.flags & AMDGPU_VM_PAGE_READABLE == 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    if va.flags & AMDGPU_VM_MTYPE_MASK != AMDGPU_VM_MTYPE_DEFAULT {
        return Err(Errno::EOPNOTSUPP);
    }
    let read_only = va.flags & AMDGPU_VM_PAGE_WRITEABLE == 0;
    let executable = va.flags & AMDGPU_VM_PAGE_EXECUTABLE != 0;
    Ok((read_only, executable))
}
