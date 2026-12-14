// SPDX-License-Identifier: GPL-3.0-only

use core::mem::offset_of;

use ftlproxy_amdgpu::{Use, info_query};
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::rewrite::Malformed;
use ftlproxy_core::walk::{Feature, Operation};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_CHUNK_ID_BO_HANDLES, AMDGPU_CHUNK_ID_CP_GFX_SHADOW, AMDGPU_CHUNK_ID_DEPENDENCIES,
    AMDGPU_CHUNK_ID_FENCE, AMDGPU_CHUNK_ID_IB, AMDGPU_CHUNK_ID_SCHEDULED_DEPENDENCIES,
    AMDGPU_CHUNK_ID_SYNCOBJ_IN, AMDGPU_CHUNK_ID_SYNCOBJ_OUT,
    AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL, AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT,
    AMDGPU_CTX_OP_ALLOC_CTX, AMDGPU_CTX_OP_FREE_CTX, AMDGPU_CTX_OP_GET_STABLE_PSTATE,
    AMDGPU_CTX_OP_QUERY_STATE, AMDGPU_CTX_OP_QUERY_STATE2, AMDGPU_CTX_OP_SET_STABLE_PSTATE,
    AMDGPU_CTX_PRIORITY_LOW, AMDGPU_CTX_PRIORITY_NORMAL, AMDGPU_CTX_PRIORITY_UNSET,
    AMDGPU_CTX_PRIORITY_VERY_LOW, AMDGPU_GEM_CREATE_COHERENT,
    AMDGPU_GEM_CREATE_CPU_ACCESS_REQUIRED, AMDGPU_GEM_CREATE_CPU_GTT_USWC,
    AMDGPU_GEM_CREATE_DISCARDABLE, AMDGPU_GEM_CREATE_EXPLICIT_SYNC,
    AMDGPU_GEM_CREATE_EXT_COHERENT, AMDGPU_GEM_CREATE_GFX12_DCC,
    AMDGPU_GEM_CREATE_NO_CPU_ACCESS, AMDGPU_GEM_CREATE_UNCACHED, AMDGPU_GEM_CREATE_VM_ALWAYS_VALID,
    AMDGPU_GEM_CREATE_VRAM_CLEARED, AMDGPU_GEM_CREATE_VRAM_CONTIGUOUS,
    AMDGPU_GEM_CREATE_VRAM_WIPE_ON_RELEASE, AMDGPU_GEM_DOMAIN_CPU, AMDGPU_GEM_DOMAIN_GTT,
    AMDGPU_GEM_DOMAIN_VRAM, AMDGPU_GEM_OP_GET_GEM_CREATE_INFO, AMDGPU_GEM_OP_SET_PLACEMENT,
    AMDGPU_IB_FLAG_CE, AMDGPU_IB_FLAG_EMIT_MEM_SYNC, AMDGPU_IB_FLAG_PREAMBLE,
    AMDGPU_IB_FLAG_PREEMPT, AMDGPU_IB_FLAG_RESET_GDS_MAX_WAVE_ID,
    AMDGPU_IB_FLAG_TC_WB_NOT_INVALIDATE, AMDGPU_IDS_FLAGS_TMZ, AMDGPU_INFO_ACCEL_WORKING,
    AMDGPU_INFO_DEV_INFO, AMDGPU_INFO_FW_VERSION, AMDGPU_INFO_GDS_CONFIG, AMDGPU_INFO_GPUVM_FAULT,
    AMDGPU_INFO_GTT_USAGE, AMDGPU_INFO_HW_IP_COUNT, AMDGPU_INFO_HW_IP_INFO, AMDGPU_INFO_MAX_IBS,
    AMDGPU_INFO_MEMORY, AMDGPU_INFO_NUM_BYTES_MOVED, AMDGPU_INFO_NUM_EVICTIONS,
    AMDGPU_INFO_NUM_HANDLES, AMDGPU_INFO_NUM_VRAM_CPU_PAGE_FAULTS,
    AMDGPU_INFO_RAS_ENABLED_FEATURES, AMDGPU_INFO_READ_MMR_REG, AMDGPU_INFO_SENSOR,
    AMDGPU_INFO_TIMESTAMP, AMDGPU_INFO_VBIOS, AMDGPU_INFO_VCE_CLOCK_TABLE, AMDGPU_INFO_VIDEO_CAPS,
    AMDGPU_INFO_VIS_VRAM_USAGE, AMDGPU_INFO_VRAM_GTT, AMDGPU_INFO_VRAM_LOST_COUNTER,
    AMDGPU_INFO_VRAM_USAGE, AMDGPU_VA_OP_CLEAR, AMDGPU_VA_OP_MAP, AMDGPU_VA_OP_REPLACE,
    AMDGPU_VA_OP_UNMAP, AMDGPU_VM_DELAY_UPDATE, AMDGPU_VM_MTYPE_CC, AMDGPU_VM_MTYPE_NC,
    AMDGPU_VM_MTYPE_RW, AMDGPU_VM_MTYPE_UC, AMDGPU_VM_MTYPE_WC, AMDGPU_VM_OP_RESERVE_VMID,
    AMDGPU_VM_OP_UNRESERVE_VMID, AMDGPU_VM_PAGE_EXECUTABLE, AMDGPU_VM_PAGE_NOALLOC,
    AMDGPU_VM_PAGE_PRT, AMDGPU_VM_PAGE_READABLE, AMDGPU_VM_PAGE_WRITEABLE, DrmAmdgpuInfoDevice,
};
use zerocopy::{FromBytes, IntoBytes};

use crate::AmdgpuHost;

const PRIORITY_NORMAL: i32 = AMDGPU_CTX_PRIORITY_NORMAL.cast_signed();
const DOMAIN_CPU: u64 = AMDGPU_GEM_DOMAIN_CPU as u64;
const DOMAIN_GTT: u64 = AMDGPU_GEM_DOMAIN_GTT as u64;
const DOMAIN_VRAM: u64 = AMDGPU_GEM_DOMAIN_VRAM as u64;

const FLAG_CPU_ACCESS_REQUIRED: u64 = AMDGPU_GEM_CREATE_CPU_ACCESS_REQUIRED as u64;
const FLAG_NO_CPU_ACCESS: u64 = AMDGPU_GEM_CREATE_NO_CPU_ACCESS as u64;
const FLAG_CPU_GTT_USWC: u64 = AMDGPU_GEM_CREATE_CPU_GTT_USWC as u64;
const FLAG_VRAM_CLEARED: u64 = AMDGPU_GEM_CREATE_VRAM_CLEARED as u64;
const FLAG_VRAM_CONTIGUOUS: u64 = AMDGPU_GEM_CREATE_VRAM_CONTIGUOUS as u64;
const FLAG_VM_ALWAYS_VALID: u64 = AMDGPU_GEM_CREATE_VM_ALWAYS_VALID as u64;
const FLAG_EXPLICIT_SYNC: u64 = AMDGPU_GEM_CREATE_EXPLICIT_SYNC as u64;
const FLAG_VRAM_WIPE_ON_RELEASE: u64 = AMDGPU_GEM_CREATE_VRAM_WIPE_ON_RELEASE as u64;
const FLAG_DISCARDABLE: u64 = AMDGPU_GEM_CREATE_DISCARDABLE as u64;
const FLAG_COHERENT: u64 = AMDGPU_GEM_CREATE_COHERENT as u64;
const FLAG_UNCACHED: u64 = AMDGPU_GEM_CREATE_UNCACHED as u64;
const FLAG_EXT_COHERENT: u64 = AMDGPU_GEM_CREATE_EXT_COHERENT as u64;
const FLAG_GFX12_DCC: u64 = AMDGPU_GEM_CREATE_GFX12_DCC as u64;

impl Policy for AmdgpuHost {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        match used.downcast::<Use>() {
            Some(known) if allowed(*known) => Ok(()),
            Some(_) => Err(UseDenied::Use),
            None => Err(UseDenied::ForeignUse(used.type_name())),
        }
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        (operation == info_query(AMDGPU_INFO_DEV_INFO))
            .then_some(HostRewrite::Data(rewrite_dev_info))
    }
}

const fn allowed(used: Use) -> bool {
    match used {
        Use::GemDomain(domain) => matches!(domain, DOMAIN_CPU | DOMAIN_GTT | DOMAIN_VRAM),
        Use::GemCreateFlag(flag) => matches!(
            flag,
            FLAG_CPU_ACCESS_REQUIRED
                | FLAG_NO_CPU_ACCESS
                | FLAG_CPU_GTT_USWC
                | FLAG_VRAM_CLEARED
                | FLAG_VRAM_CONTIGUOUS
                | FLAG_VM_ALWAYS_VALID
                | FLAG_EXPLICIT_SYNC
                | FLAG_VRAM_WIPE_ON_RELEASE
                | FLAG_DISCARDABLE
                | FLAG_COHERENT
                | FLAG_UNCACHED
                | FLAG_EXT_COHERENT
                | FLAG_GFX12_DCC
        ),
        Use::CtxOp(op) => matches!(
            op,
            AMDGPU_CTX_OP_ALLOC_CTX
                | AMDGPU_CTX_OP_FREE_CTX
                | AMDGPU_CTX_OP_QUERY_STATE
                | AMDGPU_CTX_OP_QUERY_STATE2
                | AMDGPU_CTX_OP_GET_STABLE_PSTATE
                | AMDGPU_CTX_OP_SET_STABLE_PSTATE
        ),
        Use::CtxPriority(priority) => matches!(
            priority,
            AMDGPU_CTX_PRIORITY_UNSET
                | AMDGPU_CTX_PRIORITY_VERY_LOW
                | AMDGPU_CTX_PRIORITY_LOW
                | PRIORITY_NORMAL
        ),
        Use::VaOp(op) => matches!(
            op,
            AMDGPU_VA_OP_MAP | AMDGPU_VA_OP_UNMAP | AMDGPU_VA_OP_CLEAR | AMDGPU_VA_OP_REPLACE
        ),
        Use::VaFlag(flag) => matches!(
            flag,
            AMDGPU_VM_DELAY_UPDATE
                | AMDGPU_VM_PAGE_READABLE
                | AMDGPU_VM_PAGE_WRITEABLE
                | AMDGPU_VM_PAGE_EXECUTABLE
                | AMDGPU_VM_PAGE_PRT
                | AMDGPU_VM_PAGE_NOALLOC
                | AMDGPU_VM_MTYPE_NC
                | AMDGPU_VM_MTYPE_WC
                | AMDGPU_VM_MTYPE_CC
                | AMDGPU_VM_MTYPE_UC
                | AMDGPU_VM_MTYPE_RW
        ),
        Use::CsChunk(chunk) => matches!(
            chunk,
            AMDGPU_CHUNK_ID_IB
                | AMDGPU_CHUNK_ID_FENCE
                | AMDGPU_CHUNK_ID_DEPENDENCIES
                | AMDGPU_CHUNK_ID_SYNCOBJ_IN
                | AMDGPU_CHUNK_ID_SYNCOBJ_OUT
                | AMDGPU_CHUNK_ID_BO_HANDLES
                | AMDGPU_CHUNK_ID_SCHEDULED_DEPENDENCIES
                | AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT
                | AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL
                | AMDGPU_CHUNK_ID_CP_GFX_SHADOW
        ),
        Use::IbFlag(flag) => matches!(
            flag,
            AMDGPU_IB_FLAG_CE
                | AMDGPU_IB_FLAG_PREAMBLE
                | AMDGPU_IB_FLAG_PREEMPT
                | AMDGPU_IB_FLAG_TC_WB_NOT_INVALIDATE
                | AMDGPU_IB_FLAG_RESET_GDS_MAX_WAVE_ID
                | AMDGPU_IB_FLAG_EMIT_MEM_SYNC
        ),
        Use::InfoQuery(query) => allowed_info_query(query),
        Use::GemOp(op) => matches!(
            op,
            AMDGPU_GEM_OP_GET_GEM_CREATE_INFO | AMDGPU_GEM_OP_SET_PLACEMENT
        ),
        Use::VmOp(op) => matches!(op, AMDGPU_VM_OP_RESERVE_VMID | AMDGPU_VM_OP_UNRESERVE_VMID),
    }
}

const fn allowed_info_query(query: u32) -> bool {
    matches!(
        query,
        AMDGPU_INFO_ACCEL_WORKING
            | AMDGPU_INFO_HW_IP_INFO
            | AMDGPU_INFO_HW_IP_COUNT
            | AMDGPU_INFO_TIMESTAMP
            | AMDGPU_INFO_FW_VERSION
            | AMDGPU_INFO_NUM_BYTES_MOVED
            | AMDGPU_INFO_VRAM_USAGE
            | AMDGPU_INFO_GTT_USAGE
            | AMDGPU_INFO_GDS_CONFIG
            | AMDGPU_INFO_VRAM_GTT
            | AMDGPU_INFO_READ_MMR_REG
            | AMDGPU_INFO_DEV_INFO
            | AMDGPU_INFO_VIS_VRAM_USAGE
            | AMDGPU_INFO_NUM_EVICTIONS
            | AMDGPU_INFO_MEMORY
            | AMDGPU_INFO_VCE_CLOCK_TABLE
            | AMDGPU_INFO_VBIOS
            | AMDGPU_INFO_NUM_HANDLES
            | AMDGPU_INFO_SENSOR
            | AMDGPU_INFO_NUM_VRAM_CPU_PAGE_FAULTS
            | AMDGPU_INFO_VRAM_LOST_COUNTER
            | AMDGPU_INFO_RAS_ENABLED_FEATURES
            | AMDGPU_INFO_VIDEO_CAPS
            | AMDGPU_INFO_MAX_IBS
            | AMDGPU_INFO_GPUVM_FAULT
    )
}

fn rewrite_dev_info(data: &mut [u8]) -> Result<(), Malformed> {
    if data.len() > size_of::<DrmAmdgpuInfoDevice>() {
        return Err(Malformed);
    }
    let ids_offset = offset_of!(DrmAmdgpuInfoDevice, ids_flags);
    if let Some(slot) = data.get_mut(ids_offset..ids_offset + size_of::<u64>()) {
        let mut flags = u64::read_from_bytes(slot).map_err(|_| Malformed)?;
        flags &= !u64::from(AMDGPU_IDS_FLAGS_TMZ);
        slot.copy_from_slice(flags.as_bytes());
    }
    let userq_offset = offset_of!(DrmAmdgpuInfoDevice, userq_ip_mask);
    if let Some(slot) = data.get_mut(userq_offset..userq_offset + size_of::<u32>()) {
        slot.copy_from_slice(0u32.as_bytes());
    }
    Ok(())
}
