// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::rewrite::Malformed;
use ftlproxy_core::walk::{Feature, Operation};
use ftlproxy_uapi_xe::{
    DRM_XE_DEVICE_QUERY_CONFIG, DRM_XE_DEVICE_QUERY_PXP_STATUS, DRM_XE_EXEC_QUEUE_LOW_LATENCY_HINT,
    DRM_XE_EXEC_QUEUE_SET_DISABLE_STATE_CACHE_PERF_FIX, DRM_XE_EXEC_QUEUE_SET_PROPERTY_PRIORITY,
    DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE, DRM_XE_EXEC_QUEUE_SET_PROPERTY_TIMESLICE,
    DRM_XE_GEM_CREATE_FLAG_DEFER_BACKING, DRM_XE_GEM_CREATE_FLAG_NEEDS_VISIBLE_VRAM,
    DRM_XE_GEM_CREATE_FLAG_NO_COMPRESSION, DRM_XE_GEM_CREATE_FLAG_SCANOUT,
    DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE, DRM_XE_MEM_RANGE_ATTR_ATOMIC,
    DRM_XE_MEM_RANGE_ATTR_PAT, DRM_XE_MEM_RANGE_ATTR_PREFERRED_LOC,
    DRM_XE_QUERY_CONFIG_FLAG_HAS_CPU_ADDR_MIRROR, DRM_XE_QUERY_CONFIG_FLAG_HAS_PURGING_SUPPORT,
    DRM_XE_QUERY_CONFIG_FLAGS, DRM_XE_VM_BIND_FLAG_CHECK_PXP, DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR,
    DRM_XE_VM_BIND_FLAG_DECOMPRESS, DRM_XE_VM_BIND_FLAG_DUMPABLE, DRM_XE_VM_BIND_FLAG_IMMEDIATE,
    DRM_XE_VM_BIND_FLAG_NULL, DRM_XE_VM_BIND_FLAG_READONLY, DRM_XE_VM_BIND_OP_MAP,
    DRM_XE_VM_BIND_OP_PREFETCH, DRM_XE_VM_BIND_OP_UNMAP, DRM_XE_VM_BIND_OP_UNMAP_ALL,
    DRM_XE_VM_CREATE_FLAG_FAULT_MODE, DRM_XE_VM_CREATE_FLAG_LR_MODE,
    DRM_XE_VM_CREATE_FLAG_SCRATCH_PAGE, DRM_XE_VMA_ATTR_PURGEABLE_STATE, DrmXeQueryConfig,
};
use ftlproxy_xe::rewrite::update;
use ftlproxy_xe::{Use, device_query};
use zerocopy::FromBytes;

use crate::XeHost;

impl Policy for XeHost {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        match used.downcast::<Use>() {
            Some(known) if allowed(*known) => Ok(()),
            Some(_) => Err(UseDenied::Use),
            None => Err(UseDenied::ForeignUse(used.type_name())),
        }
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        if operation == device_query(DRM_XE_DEVICE_QUERY_CONFIG) {
            return Some(HostRewrite::Data(|data| {
                config_flags(data, config_flags_mask())
            }));
        }
        let pxp_allowed = PXP.iter().all(|used| allowed(*used));
        (operation == device_query(DRM_XE_DEVICE_QUERY_PXP_STATUS) && !pxp_allowed)
            .then_some(HostRewrite::Unsupported)
    }
}

const fn allowed(used: Use) -> bool {
    match used {
        Use::GemCreateFlag(flag) => matches!(
            flag,
            DRM_XE_GEM_CREATE_FLAG_DEFER_BACKING
                | DRM_XE_GEM_CREATE_FLAG_SCANOUT
                | DRM_XE_GEM_CREATE_FLAG_NEEDS_VISIBLE_VRAM
                | DRM_XE_GEM_CREATE_FLAG_NO_COMPRESSION
        ),
        Use::GemCreateProperty(_) => false,
        Use::VmCreateFlag(flag) => matches!(
            flag,
            DRM_XE_VM_CREATE_FLAG_SCRATCH_PAGE | DRM_XE_VM_CREATE_FLAG_LR_MODE
        ),
        Use::VmBindOperation(op) => matches!(
            op,
            DRM_XE_VM_BIND_OP_MAP
                | DRM_XE_VM_BIND_OP_UNMAP
                | DRM_XE_VM_BIND_OP_UNMAP_ALL
                | DRM_XE_VM_BIND_OP_PREFETCH
        ),
        Use::VmBindFlag(flag) => matches!(
            flag,
            DRM_XE_VM_BIND_FLAG_READONLY
                | DRM_XE_VM_BIND_FLAG_IMMEDIATE
                | DRM_XE_VM_BIND_FLAG_NULL
                | DRM_XE_VM_BIND_FLAG_DUMPABLE
                | DRM_XE_VM_BIND_FLAG_DECOMPRESS
        ),
        Use::ExecQueueFlag(flag) => flag == DRM_XE_EXEC_QUEUE_LOW_LATENCY_HINT,
        Use::ExecQueueProperty(property) => matches!(
            property,
            DRM_XE_EXEC_QUEUE_SET_PROPERTY_PRIORITY
                | DRM_XE_EXEC_QUEUE_SET_PROPERTY_TIMESLICE
                | DRM_XE_EXEC_QUEUE_SET_DISABLE_STATE_CACHE_PERF_FIX
        ),
        Use::MadviseAttribute(attribute) => matches!(
            attribute,
            DRM_XE_MEM_RANGE_ATTR_PREFERRED_LOC
                | DRM_XE_MEM_RANGE_ATTR_ATOMIC
                | DRM_XE_MEM_RANGE_ATTR_PAT
        ),
    }
}

const ADVERTISES: &[(u32, &[Use])] = &[
    (
        DRM_XE_QUERY_CONFIG_FLAG_HAS_CPU_ADDR_MIRROR,
        &[
            Use::VmCreateFlag(DRM_XE_VM_CREATE_FLAG_FAULT_MODE),
            Use::VmBindFlag(DRM_XE_VM_BIND_FLAG_CPU_ADDR_MIRROR),
        ],
    ),
    (
        DRM_XE_QUERY_CONFIG_FLAG_HAS_PURGING_SUPPORT,
        &[Use::MadviseAttribute(DRM_XE_VMA_ATTR_PURGEABLE_STATE)],
    ),
];

fn config_flags_mask() -> u64 {
    mask_of(allowed, ADVERTISES)
}

const _: () = assert!(size_of::<DrmXeQueryConfig>() % size_of::<u64>() == 0);

fn config_flags(data: &mut [u8], mask: u64) -> Result<(), Malformed> {
    let param_len = size_of::<u64>();
    let (header, params) = <DrmXeQueryConfig>::read_from_prefix(data).map_err(|_| Malformed)?;
    if params.len() != header.num_params as usize * param_len {
        return Err(Malformed);
    }
    let first = size_of::<DrmXeQueryConfig>() / param_len;
    let flags = data
        .chunks_exact_mut(param_len)
        .nth(first + DRM_XE_QUERY_CONFIG_FLAGS as usize)
        .ok_or(Malformed)?;
    update(flags, |value: &mut u64| {
        *value &= mask;
    })
}

fn mask_of(allows: impl Fn(Use) -> bool, advertises: &[(u32, &[Use])]) -> u64 {
    advertises
        .iter()
        .filter(|(_, uses)| !uses.iter().all(|used| allows(*used)))
        .fold(u64::MAX, |mask, (flag, _)| mask & !u64::from(*flag))
}

const PXP: &[Use] = &[
    Use::GemCreateProperty(DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE),
    Use::ExecQueueProperty(DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE),
    Use::VmBindFlag(DRM_XE_VM_BIND_FLAG_CHECK_PXP),
];

#[cfg(test)]
mod tests;
