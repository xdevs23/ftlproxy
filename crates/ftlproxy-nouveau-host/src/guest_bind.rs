// SPDX-License-Identifier: GPL-3.0-only

//! A bind of nouveau as the host runs it. The bind passes through unchanged, and the ranges whose
//! mappings it replaces leave the memory of the guest that the VM maps.

use std::ops::Range as Span;

use ftlproxy_host_driver::bind::{GuestRamObjects, RewrittenBind};
use ftlproxy_uapi_nouveau::{
    DRM_NOUVEAU_VM_BIND_OP_MAP, DRM_NOUVEAU_VM_BIND_OP_UNMAP, DRM_NOUVEAU_VM_BIND_SPARSE,
    DrmNouveauVmBind, DrmNouveauVmBindOp,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::ObjectId;
use zerocopy::FromBytes;

pub(crate) fn rewrite(
    args: &[u8],
    segments: &[u8],
    objects: &mut dyn GuestRamObjects,
) -> Result<RewrittenBind, Errno> {
    let bind = DrmNouveauVmBind::read_from_bytes(args).map_err(|_| Errno::EINVAL)?;
    for op in operations(&bind, segments)? {
        if let Some(span) = replaced(&op, objects)? {
            objects.unmap(span);
        }
        objects.finish_operation()?;
    }
    Ok(RewrittenBind::Ioctl {
        args: args.to_vec(),
        segments: segments.to_vec(),
    })
}

/// The range whose mappings the operation `op` replaces. A sparse map reserves a range that no
/// mapping may overlap, by `nouveau_uvma_region_create` in `drivers/gpu/drm/nouveau/nouveau_uvmm.c`
/// of Linux 7.3.5, checked 2026-12-18, so it replaces none.
fn replaced(
    op: &DrmNouveauVmBindOp,
    objects: &mut dyn GuestRamObjects,
) -> Result<Option<Span<u64>>, Errno> {
    let span = op.addr..op.addr.checked_add(op.range).ok_or(Errno::EINVAL)?;
    let sparse = op.flags & DRM_NOUVEAU_VM_BIND_SPARSE != 0;
    match op.op {
        DRM_NOUVEAU_VM_BIND_OP_MAP if sparse => Ok(None),
        DRM_NOUVEAU_VM_BIND_OP_MAP => {
            let guest_ram = ObjectId::new(op.handle).is_some_and(|id| objects.is_in_guest_ram(id));
            if guest_ram {
                return Err(Errno::EOPNOTSUPP);
            }
            Ok(Some(span))
        }
        DRM_NOUVEAU_VM_BIND_OP_UNMAP => Ok(Some(span)),
        _ => Err(Errno::EINVAL),
    }
}

/// The operations of `bind`, from the first segment of `segments`, which the array of operations
/// fills when the bind has any.
fn operations(bind: &DrmNouveauVmBind, segments: &[u8]) -> Result<Vec<DrmNouveauVmBindOp>, Errno> {
    if bind.op_count == 0 {
        return Ok(Vec::new());
    }
    let mut segments = segments.to_vec();
    let bytes = Segments::new(&mut segments)
        .next()
        .ok_or(Errno::EINVAL)?
        .map_err(|_| Errno::EINVAL)?;
    let (ops, rest) = bytes.as_chunks::<{ size_of::<DrmNouveauVmBindOp>() }>();
    if ops.len() != bind.op_count as usize || !rest.is_empty() {
        return Err(Errno::EINVAL);
    }
    ops.iter()
        .map(|op| DrmNouveauVmBindOp::read_from_bytes(op).map_err(|_| Errno::EINVAL))
        .collect()
}
