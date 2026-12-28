// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Buffer objects: `GEM_NEW`, `GEM_INFO`, `GEM_CPU_PREP` and `GEM_CPU_FINI`, after
//! `drivers/gpu/drm/nouveau/nouveau_gem.c`.
//!
//! A reply reports the size of an object in the guest, its requested size rounded up to a page,
//! where the kernel reports the size to which it aligned the object for the device. A guest maps no
//! more than that size. NVK keeps the size that it requested for an object it creates and reads the
//! reported size only for an object that it imports (`nouveau_ws_bo_new_tiled_locked` and
//! `nouveau_ws_bo_from_dma_buf_locked` in `src/nouveau/winsys/nouveau_bo.c` of Mesa 26.3.1, checked
//! on 2026-12-18).

use ftlproxy_core::walk::{
    FactObject, Name, ObjectFact, Residence, Visitor, VmRef, Walk, report_bits,
};
use ftlproxy_uapi_nouveau::{
    DrmNouveauGemCpuFini, DrmNouveauGemCpuPrep, DrmNouveauGemInfo, DrmNouveauGemNew,
    NOUVEAU_GEM_CPU_PREP_NOWAIT, NOUVEAU_GEM_CPU_PREP_WRITE, NOUVEAU_GEM_DOMAIN_COHERENT,
    NOUVEAU_GEM_DOMAIN_CPU, NOUVEAU_GEM_DOMAIN_GART, NOUVEAU_GEM_DOMAIN_MAPPABLE,
    NOUVEAU_GEM_DOMAIN_NO_SHARE, NOUVEAU_GEM_DOMAIN_VRAM,
};
use ftlproxy_wire::Errno;

use crate::{PAGE_SIZE, Refusal, Use};

const KNOWN_DOMAINS: u32 = NOUVEAU_GEM_DOMAIN_CPU
    | NOUVEAU_GEM_DOMAIN_VRAM
    | NOUVEAU_GEM_DOMAIN_GART
    | NOUVEAU_GEM_DOMAIN_MAPPABLE
    | NOUVEAU_GEM_DOMAIN_COHERENT
    | NOUVEAU_GEM_DOMAIN_NO_SHARE;

pub(crate) struct GemNew;

impl Walk for GemNew {
    type Struct = DrmNouveauGemNew;

    fn walk<V: Visitor>(s: &mut DrmNouveauGemNew, v: &mut V) -> Result<(), V::Error> {
        let info = &mut s.info;
        if info.domain & !KNOWN_DOMAINS != 0 {
            return v.deny(&Refusal::UnknownDomain);
        }
        let size = match info.size {
            0 => None,
            size => size.checked_next_multiple_of(PAGE_SIZE),
        };
        let Some(size) = size else {
            return v.deny(&Refusal::ObjectSize);
        };
        report_bits(v, info.domain, Use::GemDomain)?;
        v.scalar(&mut info.domain)?;
        let vm_private = info.domain & NOUVEAU_GEM_DOMAIN_NO_SHARE != 0;
        let new = Name::NewObject {
            size,
            residence: Residence::Host,
            vm: vm_private.then_some(VmRef::OfFile),
            unknown: Errno::EINVAL,
            export_refused: vm_private.then_some(Errno::EPERM),
        };
        v.object_fact(&mut info.size, FactObject::New, ObjectFact::Size)?;
        v.names(&mut info.handle, new)?;
        v.scalar(&mut info.offset)?;
        v.object_fact(
            &mut info.map_handle,
            FactObject::New,
            ObjectFact::MmapOffset,
        )?;
        v.scalar(&mut info.tile_mode)?;
        v.scalar(&mut info.tile_flags)?;
        v.scalar(&mut s.channel_hint)?;
        v.scalar(&mut s.align)
    }
}

pub(crate) struct GemInfo;

impl Walk for GemInfo {
    type Struct = DrmNouveauGemInfo;

    fn walk<V: Visitor>(s: &mut DrmNouveauGemInfo, v: &mut V) -> Result<(), V::Error> {
        let object = FactObject::Handle(s.handle);
        v.names(&mut s.handle, Name::Object)?;
        v.scalar(&mut s.domain)?;
        v.object_fact(&mut s.size, object, ObjectFact::Size)?;
        v.scalar(&mut s.offset)?;
        v.object_fact(&mut s.map_handle, object, ObjectFact::MmapOffset)?;
        v.scalar(&mut s.tile_mode)?;
        v.scalar(&mut s.tile_flags)
    }
}

pub(crate) struct CpuPrep;

impl Walk for CpuPrep {
    type Struct = DrmNouveauGemCpuPrep;

    fn walk<V: Visitor>(s: &mut DrmNouveauGemCpuPrep, v: &mut V) -> Result<(), V::Error> {
        if s.flags & !(NOUVEAU_GEM_CPU_PREP_NOWAIT | NOUVEAU_GEM_CPU_PREP_WRITE) != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        v.names(&mut s.handle, Name::Object)?;
        v.scalar(&mut s.flags)
    }
}

pub(crate) struct CpuFini;

impl Walk for CpuFini {
    type Struct = DrmNouveauGemCpuFini;

    fn walk<V: Visitor>(s: &mut DrmNouveauGemCpuFini, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.handle, Name::Object)
    }
}
