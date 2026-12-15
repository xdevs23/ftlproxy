// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The meaning of the amdgpu uAPI: the walks of the argument structs, [`Amdgpu`], the registry of
//! the ioctls that cross to the host, the registry of `AMDGPU_INFO` queries with their maximum
//! return sizes, and the rewrites of query data as pure functions of the data and of facts the
//! caller passes in. The module [`guest`] implements [`ftlproxy_core::driver::Driver`], with
//! which the guest forwards the ioctls of a driver, for [`Amdgpu`].

#![no_std]
#![forbid(unsafe_code)]

use ftlproxy_core::drm::GemClose;
use ftlproxy_core::walk::{Completion, Feature, Ioctl, Operation, Registry, Rule, Visitor};
use ftlproxy_core::{DrmName, EngineClass};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_CTX_PRIORITY_NORMAL, AMDGPU_HW_IP_COMPUTE, AMDGPU_HW_IP_DMA, AMDGPU_HW_IP_GFX,
    AMDGPU_HW_IP_NUM, AMDGPU_HW_IP_UVD, AMDGPU_HW_IP_UVD_ENC, AMDGPU_HW_IP_VCE,
    AMDGPU_HW_IP_VCN_DEC, AMDGPU_HW_IP_VCN_ENC, AMDGPU_HW_IP_VCN_JPEG, AMDGPU_HW_IP_VPE,
    AMDGPU_INFO_UQ_FW_AREAS, DRM_IOCTL_AMDGPU_BO_LIST, DRM_IOCTL_AMDGPU_CS, DRM_IOCTL_AMDGPU_CTX,
    DRM_IOCTL_AMDGPU_GEM_CREATE, DRM_IOCTL_AMDGPU_GEM_METADATA, DRM_IOCTL_AMDGPU_GEM_OP,
    DRM_IOCTL_AMDGPU_GEM_VA, DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE, DRM_IOCTL_AMDGPU_INFO,
    DRM_IOCTL_AMDGPU_VM, DRM_IOCTL_AMDGPU_WAIT_CS, DRM_IOCTL_AMDGPU_WAIT_FENCES,
};
use ftlproxy_wire::Errno;

pub mod bo_list;
pub mod cs;
pub mod ctx;
pub mod gem;
pub mod guest;
pub mod info;
pub mod nr;
pub mod register;
pub mod rewrite;
pub mod va;
pub mod vm;

/// The name of the DRM driver of the host whose uAPI this crate describes, as
/// `DRM_IOCTL_VERSION` reports it. Mesa chooses RADV and radeonsi by it.
pub const DRIVER_NAME: &str = "amdgpu";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    ObjectSize,
    NoDomain,
    UnknownFlag,
    UnknownValue,
    UnknownIpType,
    ElementSize,
    ChunkLength,
    UnknownChunk,
    UnknownQuery,
    QuerySize,
    MetadataSize,
    MapSize,
    PrtHandle,
    NoObject,
    NoBoList,
}

impl Rule for Refusal {
    fn errno(&self) -> Errno {
        match self {
            // `amdgpu_gem_va_ioctl` in drivers/gpu/drm/amd/amdgpu/amdgpu_gem.c and
            // `amdgpu_bo_list_ioctl` in drivers/gpu/drm/amd/amdgpu/amdgpu_bo_list.c of
            // Linux 7.4-rc7 fail a missing BO or BO list handle with ENOENT, checked 2026-12-15.
            Refusal::NoObject | Refusal::NoBoList => Errno::ENOENT,
            _ => Errno::EINVAL,
        }
    }
}

/// A use of the amdgpu uAPI, which a walk reports for the policy of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// A memory domain bit of `GEM_CREATE` or `GEM_OP` (`SET_PLACEMENT`).
    GemDomain(u64),
    /// An allocation flag bit of `GEM_CREATE`.
    GemCreateFlag(u64),
    /// An operation of `CTX`.
    CtxOp(u32),
    /// A context priority of `CTX` (`ALLOC_CTX`).
    CtxPriority(i32),
    /// An operation of `GEM_VA`.
    VaOp(u32),
    /// A mapping flag bit or non-default MTYPE value of `GEM_VA`.
    VaFlag(u32),
    /// A chunk identifier of `CS`.
    CsChunk(u32),
    /// An indirect buffer flag bit of a `CS` `IB` chunk.
    IbFlag(u32),
    /// A query identifier of `INFO`.
    InfoQuery(u32),
    /// An operation of `VM`.
    VmOp(u32),
    /// An operation of `GEM_OP`.
    GemOp(u32),
}

impl Feature for Use {
    fn errno(&self) -> Errno {
        match self {
            // `amdgpu_ctx_priority_permit` in drivers/gpu/drm/amd/amdgpu/amdgpu_ctx.c of
            // Linux 7.4-rc7 fails an unpermitted high context priority with EACCES, checked
            // 2026-12-15.
            Use::CtxPriority(priority) if *priority > AMDGPU_CTX_PRIORITY_NORMAL.cast_signed() => {
                Errno::EACCES
            }
            // `amdgpu_userq_metadata_info_*` in drivers/gpu/drm/amd/amdgpu/amdgpu_kms.c of
            // Linux 7.4-rc7 fails `AMDGPU_INFO_UQ_FW_AREAS` with EOPNOTSUPP when user queues are
            // unavailable, checked 2026-12-15.
            Use::InfoQuery(AMDGPU_INFO_UQ_FW_AREAS) => Errno::EOPNOTSUPP,
            _ => Errno::EINVAL,
        }
    }
}

/// The registry of the amdgpu ioctls that cross to the host, and of `DRM_IOCTL_GEM_CLOSE` of the
/// DRM core for the objects that amdgpu creates.
#[derive(Clone, Copy, Debug, Default)]
pub struct Amdgpu;

impl DrmName for Amdgpu {
    const DRM_NAME: &'static str = DRIVER_NAME;
}

impl Registry for Amdgpu {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        [
            Ioctl::new::<gem::GemCreate, DRM_IOCTL_AMDGPU_GEM_CREATE>(),
            Ioctl::new::<GemClose, DRM_IOCTL_GEM_CLOSE>(),
            Ioctl::new::<ctx::Ctx, DRM_IOCTL_AMDGPU_CTX>(),
            Ioctl::new::<bo_list::BoList, DRM_IOCTL_AMDGPU_BO_LIST>(),
            Ioctl::new::<cs::Cs, DRM_IOCTL_AMDGPU_CS>(),
            Ioctl::new::<info::Info, DRM_IOCTL_AMDGPU_INFO>(),
            Ioctl::new::<gem::GemMetadata, DRM_IOCTL_AMDGPU_GEM_METADATA>(),
            Ioctl::new::<gem::GemWaitIdle, DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE>(),
            Ioctl::new::<va::GemVa, DRM_IOCTL_AMDGPU_GEM_VA>(),
            Ioctl::new::<cs::WaitCs, DRM_IOCTL_AMDGPU_WAIT_CS>(),
            Ioctl::new::<gem::GemOp, DRM_IOCTL_AMDGPU_GEM_OP>(),
            Ioctl::new::<cs::WaitFences, DRM_IOCTL_AMDGPU_WAIT_FENCES>(),
            Ioctl::new::<vm::Vm, DRM_IOCTL_AMDGPU_VM>(),
        ]
        .into_iter()
        .find(|ioctl| ioctl.nr() == nr)
    }

    fn file_vm(&self) -> Option<Completion> {
        Some(Completion::Syncobj)
    }
}

/// The `INFO` calls of query id `query`.
#[must_use]
pub const fn info_query(query: u32) -> Operation {
    Operation {
        nr: nr::INFO,
        selector: Some(query),
    }
}

/// The class of engines that the amdgpu uAPI numbers `ip_type`.
#[must_use]
pub fn engine_class(ip_type: u32) -> EngineClass {
    match ip_type {
        AMDGPU_HW_IP_GFX => EngineClass::Render,
        AMDGPU_HW_IP_COMPUTE => EngineClass::Compute,
        AMDGPU_HW_IP_DMA => EngineClass::Copy,
        AMDGPU_HW_IP_UVD
        | AMDGPU_HW_IP_VCE
        | AMDGPU_HW_IP_UVD_ENC
        | AMDGPU_HW_IP_VCN_DEC
        | AMDGPU_HW_IP_VCN_ENC
        | AMDGPU_HW_IP_VCN_JPEG => EngineClass::VideoDecode,
        AMDGPU_HW_IP_VPE => EngineClass::VideoEnhance,
        _ => EngineClass::Unknown(u16::try_from(ip_type).unwrap_or(u16::MAX)),
    }
}

pub(crate) const fn is_valid_ip_type(ip_type: u32) -> bool {
    ip_type < AMDGPU_HW_IP_NUM
}

pub(crate) fn flags_u32<V: Visitor>(
    v: &mut V,
    field: &mut u32,
    known: u32,
    used: fn(u32) -> Use,
) -> Result<(), V::Error> {
    if *field & !known != 0 {
        return v.deny(&Refusal::UnknownFlag);
    }
    report_bits_u32(v, *field, used)?;
    v.scalar(field)
}

pub(crate) fn report_bits_u32<V: Visitor>(
    v: &mut V,
    mut rest: u32,
    used: fn(u32) -> Use,
) -> Result<(), V::Error> {
    while rest != 0 {
        let bit = rest.isolate_lowest_one();
        v.uses(used(bit))?;
        rest &= !bit;
    }
    Ok(())
}

pub(crate) fn report_bits_u64<V: Visitor>(
    v: &mut V,
    mut rest: u64,
    used: fn(u64) -> Use,
) -> Result<(), V::Error> {
    while rest != 0 {
        let bit = rest.isolate_lowest_one();
        v.uses(used(bit))?;
        rest &= !bit;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
