// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Buffer objects: `GEM_CREATE`, after `xe_gem_create_ioctl` in `drivers/gpu/drm/xe/xe_bo.c` of
//! Linux 7.2.9, with the rule of where the forwarder stores an object. The close of an object is
//! `DRM_IOCTL_GEM_CLOSE` of the DRM core, in `ftlproxy_core::drm`.

use core::num::NonZeroU32;

use ftlproxy_core::walk::{Link, Name, Residence, Visitor, VmRef, Walk};
use ftlproxy_uapi_xe::{
    DRM_XE_GEM_CPU_CACHING_WB, DRM_XE_GEM_CPU_CACHING_WC, DRM_XE_GEM_CREATE_EXTENSION_SET_PROPERTY,
    DRM_XE_GEM_CREATE_FLAG_DEFER_BACKING, DRM_XE_GEM_CREATE_FLAG_NEEDS_VISIBLE_VRAM,
    DRM_XE_GEM_CREATE_FLAG_NO_COMPRESSION, DRM_XE_GEM_CREATE_FLAG_SCANOUT,
    DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE, DrmXeExtSetProperty, DrmXeGemCreate,
};
use ftlproxy_wire::Errno;

use crate::{Refusal, Use, flags, set_property};

/// The placement of system memory: bit 0 of the placement mask is the region of instance 0, the
/// system memory (`xe_query_mem_regions` in `xe_query.c`, and `XE_BO_FLAG_SYSTEM` as the first
/// placement flag in `xe_gem_create_ioctl`).
pub const SYSTEM_MEMORY: u32 = 1;

/// Where the forwarder stores the object that `create` creates: in guest RAM if it is placed in
/// system memory only, the CPU caches it write-back and it is not a scanout buffer, and on the host
/// otherwise.
///
/// The GPU reaches such an object with the same PAT indices as memory of the caller that a
/// userptr bind maps: xe refuses to bind a write-back object, and a userptr, with a PAT index
/// that is not coherent with the CPU (`xe_vm_bind_ioctl_validate_bo` and
/// `vm_bind_ioctl_check_args` in `xe_vm.c`). A scanout buffer is never write-back.
#[must_use]
pub fn residence(create: &DrmXeGemCreate) -> Residence {
    let write_back = u32::from(create.cpu_caching) == DRM_XE_GEM_CPU_CACHING_WB;
    let scanout = create.flags & DRM_XE_GEM_CREATE_FLAG_SCANOUT != 0;
    if create.placement == SYSTEM_MEMORY && write_back && !scanout {
        Residence::GuestRam
    } else {
        Residence::Host
    }
}

pub(crate) struct GemCreate;

impl Walk for GemCreate {
    type Struct = DrmXeGemCreate;

    fn walk<V: Visitor>(s: &mut DrmXeGemCreate, v: &mut V) -> Result<(), V::Error> {
        v.chain::<GemCreateExtension>(&mut s.extensions)?;
        if s.size == 0 {
            return v.deny(&Refusal::ObjectSize);
        }
        v.scalar(&mut s.size)?;
        if s.placement == 0 {
            return v.deny(&Refusal::NoPlacement);
        }
        v.scalar(&mut s.placement)?;
        let known = DRM_XE_GEM_CREATE_FLAG_DEFER_BACKING
            | DRM_XE_GEM_CREATE_FLAG_SCANOUT
            | DRM_XE_GEM_CREATE_FLAG_NEEDS_VISIBLE_VRAM
            | DRM_XE_GEM_CREATE_FLAG_NO_COMPRESSION;
        flags(v, &mut s.flags, known, Use::GemCreateFlag)?;
        v.scalar(&mut s.vm_id)?;
        let caching = u32::from(s.cpu_caching);
        if caching == 0 || caching > DRM_XE_GEM_CPU_CACHING_WC {
            return v.deny(&Refusal::UnknownValue);
        }
        let vm = NonZeroU32::new(s.vm_id).map(|vm| VmRef::Created(vm.get()));
        let new = Name::NewObject {
            size: s.size,
            residence: residence(s),
            vm,
            unknown: Errno::ENOENT,
            // `xe_gem_prime_export` in drivers/gpu/drm/xe/xe_dma_buf.c of Linux 7.3.5 fails an
            // object of a VM with EPERM, checked 2026-11-30.
            export_refused: vm.map(|_| Errno::EPERM),
        };
        v.names(&mut s.handle, new)?;
        v.scalar(&mut s.cpu_caching)?;
        v.reserved(&s.pad)?;
        v.reserved(&s.reserved)
    }
}

struct GemCreateExtension;

impl Walk for GemCreateExtension {
    type Struct = DrmXeExtSetProperty;

    fn walk<V: Visitor>(s: &mut DrmXeExtSetProperty, v: &mut V) -> Result<(), V::Error> {
        set_property(
            s,
            v,
            DRM_XE_GEM_CREATE_EXTENSION_SET_PROPERTY,
            DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE,
            DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE,
            Use::GemCreateProperty,
        )
    }
}

impl Link for GemCreateExtension {
    const MAX_LINKS: usize = 16;

    fn next(s: &mut DrmXeExtSetProperty) -> &mut u64 {
        &mut s.base.next_extension
    }
}

#[cfg(test)]
mod tests {
    use ftlproxy_core::walk::Feature;
    use ftlproxy_uapi_xe::{DRM_XE_PXP_TYPE_HWDRM, DRM_XE_PXP_TYPE_NONE, DrmXeUserExtension};
    use ftlproxy_wire::Errno;

    use super::*;
    use crate::tests::{Seen, refuses, walked};

    #[test]
    fn gem_create_pxp_extension_allows_none_reports_hwdrm_and_refuses_unknown() {
        let ext = |value| {
            let mut ext = DrmXeExtSetProperty {
                base: DrmXeUserExtension {
                    name: DRM_XE_GEM_CREATE_EXTENSION_SET_PROPERTY,
                    ..Default::default()
                },
                property: DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE,
                ..Default::default()
            };
            ext.anon_1.bindgen_union_field = [value];
            ext
        };
        let none = walked::<GemCreateExtension>(ext(u64::from(DRM_XE_PXP_TYPE_NONE)));
        assert!(!none.iter().any(|seen| matches!(seen, Seen::Uses(_))));
        assert!(!none.iter().any(|seen| matches!(seen, Seen::Denied(_))));

        let hwdrm = walked::<GemCreateExtension>(ext(u64::from(DRM_XE_PXP_TYPE_HWDRM)));
        let used = Use::GemCreateProperty(DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE);
        assert!(hwdrm.contains(&Seen::Uses(Some(used))));
        assert_eq!(used.errno(), Errno::ENODEV);

        assert!(refuses::<GemCreateExtension>(
            ext(99),
            Refusal::UnknownValue
        ));
    }
}
