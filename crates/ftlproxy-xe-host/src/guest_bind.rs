// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_host_driver::bind::{GuestRamObjects, MemoryMap, RewrittenBind};
use ftlproxy_uapi_xe::{
    DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR, DRM_XE_VM_BIND_FLAG_DECOMPRESS, DRM_XE_VM_BIND_FLAG_NULL,
    DRM_XE_VM_BIND_FLAG_READONLY, DRM_XE_VM_BIND_OP_MAP, DRM_XE_VM_BIND_OP_MAP_USERPTR,
    DRM_XE_VM_BIND_OP_PREFETCH, DRM_XE_VM_BIND_OP_UNMAP, DRM_XE_VM_BIND_OP_UNMAP_ALL, DrmXeVmBind,
    DrmXeVmBindOp,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::session::ObjectId;
use zerocopy::{FromBytes, IntoBytes};

pub(crate) fn rewrite(
    args: &[u8],
    segments: &[u8],
    objects: &mut dyn GuestRamObjects,
) -> Result<RewrittenBind, Errno> {
    let mut args = args.to_vec();
    let bind = DrmXeVmBind::mut_from_bytes(args.as_mut_slice()).map_err(|_| Errno::EINVAL)?;
    let (operations, rest) = operations(bind, segments)?;
    let mut rewritten = Vec::new();
    for op in operations {
        match op.op {
            DRM_XE_VM_BIND_OP_MAP => rewritten.extend(rewrite_map(op, objects)?),
            DRM_XE_VM_BIND_OP_UNMAP => {
                objects.unmap(op.addr..op.addr.checked_add(op.range).ok_or(Errno::EINVAL)?);
                rewritten.push(op);
            }
            DRM_XE_VM_BIND_OP_UNMAP_ALL => {
                let id = ObjectId::new(op.obj).ok_or(Errno::EINVAL)?;
                if objects.is_in_guest_ram(id) {
                    for span in objects.mapped_spans(id) {
                        let mut unmap = op;
                        unmap.op = DRM_XE_VM_BIND_OP_UNMAP;
                        unmap.obj = 0;
                        unmap.addr = span.start;
                        unmap.range = span.end - span.start;
                        objects.unmap(span);
                        rewritten.push(unmap);
                    }
                } else {
                    rewritten.push(op);
                }
            }
            DRM_XE_VM_BIND_OP_PREFETCH
                if objects.is_in_guest_ram(ObjectId::new(op.obj).ok_or(Errno::EINVAL)?) => {}
            _ => rewritten.push(op),
        }
        objects.finish_operation()?;
    }
    let count = u32::try_from(rewritten.len()).map_err(|_| Errno::EINVAL)?;
    let mut segments_out = Vec::new();
    match rewritten.len() {
        0 => bind.anon_1.bindgen_union_field.fill(0),
        1 => {
            bind.anon_1.bindgen_union_field.fill(0);
            bind.anon_1.bindgen_union_field.as_mut_bytes()[..size_of::<DrmXeVmBindOp>()]
                .copy_from_slice(rewritten[0].as_bytes());
        }
        _ => segment::append(&mut segments_out, rewritten.as_bytes()).map_err(|_| Errno::ENOMEM)?,
    }
    segments_out.extend_from_slice(rest);
    bind.num_binds = count;
    Ok(RewrittenBind::Ioctl {
        args,
        segments: segments_out,
    })
}

fn rewrite_map(
    op: DrmXeVmBindOp,
    objects: &mut dyn GuestRamObjects,
) -> Result<Vec<DrmXeVmBindOp>, Errno> {
    let range = op.addr..op.addr.checked_add(op.range).ok_or(Errno::EINVAL)?;
    let Some(id) = ObjectId::new(op.obj).filter(|&id| objects.is_in_guest_ram(id)) else {
        objects.unmap(range);
        return Ok(vec![op]);
    };
    if op.range == 0 || op.flags & DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR != 0 {
        return Err(Errno::EINVAL);
    }
    if op.flags & DRM_XE_VM_BIND_FLAG_NULL != 0 {
        let mut null = op;
        null.obj = 0;
        objects.unmap(range);
        return Ok(vec![null]);
    }
    if op.flags & DRM_XE_VM_BIND_FLAG_DECOMPRESS != 0 {
        return Err(Errno::EINVAL);
    }
    let [offset] = op.anon_1.bindgen_union_field;
    let userptr = |map: MemoryMap| {
        let mut userptr = op;
        userptr.op = DRM_XE_VM_BIND_OP_MAP_USERPTR;
        userptr.obj = 0;
        userptr.addr = map.addr();
        userptr.range = map.range();
        userptr.anon_1.bindgen_union_field =
            [u64::try_from(map.start()).map_err(|_| Errno::EINVAL)?];
        Ok(userptr)
    };
    let read_only = op.flags & DRM_XE_VM_BIND_FLAG_READONLY != 0;
    let executable = false;
    objects
        .map_pages(id, offset, op.range, op.addr, read_only, executable)?
        .into_iter()
        .map(userptr)
        .collect()
}

fn operations<'a>(
    bind: &mut DrmXeVmBind,
    segments: &'a [u8],
) -> Result<(Vec<DrmXeVmBindOp>, &'a [u8]), Errno> {
    match bind.num_binds {
        0 => Ok((Vec::new(), segments)),
        1 => {
            let bytes = bind.anon_1.bindgen_union_field.as_bytes();
            let op = DrmXeVmBindOp::read_from_prefix(bytes)
                .map_err(|_| Errno::EINVAL)?
                .0;
            Ok((vec![op], segments))
        }
        count => {
            let len = size_of::<DrmXeVmBindOp>()
                .checked_mul(count as usize)
                .ok_or(Errno::EINVAL)?;
            let encoded = segment::encoded_len(u32::try_from(len).map_err(|_| Errno::EINVAL)?);
            let (head, rest) = segments.split_at_checked(encoded).ok_or(Errno::EINVAL)?;
            let mut head = head.to_vec();
            let bytes = Segments::new(&mut head)
                .next()
                .ok_or(Errno::EINVAL)?
                .map_err(|_| Errno::EINVAL)?;
            if bytes.len() != len {
                return Err(Errno::EINVAL);
            }
            let operations = bytes
                .as_chunks::<{ size_of::<DrmXeVmBindOp>() }>()
                .0
                .iter()
                .map(|bytes| DrmXeVmBindOp::read_from_bytes(bytes).map_err(|_| Errno::EINVAL))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((operations, rest))
        }
    }
}
