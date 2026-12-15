// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Device queries: `DRM_IOCTL_AMDGPU_INFO`.

use ftlproxy_core::walk::{Dir, Visitor, Walk};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_HW_IP_COMPUTE, AMDGPU_HW_IP_DMA, AMDGPU_HW_IP_GFX, AMDGPU_HW_IP_NUM,
    AMDGPU_INFO_ACCEL_WORKING, AMDGPU_INFO_CRTC_FROM_ID, AMDGPU_INFO_DEV_INFO, AMDGPU_INFO_FW_ASD,
    AMDGPU_INFO_FW_CAP, AMDGPU_INFO_FW_DMCU, AMDGPU_INFO_FW_DMCUB, AMDGPU_INFO_FW_GFX_CE,
    AMDGPU_INFO_FW_GFX_ME, AMDGPU_INFO_FW_GFX_MEC, AMDGPU_INFO_FW_GFX_PFP, AMDGPU_INFO_FW_GFX_RLC,
    AMDGPU_INFO_FW_GFX_RLC_RESTORE_LIST_CNTL, AMDGPU_INFO_FW_GFX_RLC_RESTORE_LIST_GPM_MEM,
    AMDGPU_INFO_FW_GFX_RLC_RESTORE_LIST_SRM_MEM, AMDGPU_INFO_FW_GFX_RLCP, AMDGPU_INFO_FW_GFX_RLCV,
    AMDGPU_INFO_FW_GMC, AMDGPU_INFO_FW_IMU, AMDGPU_INFO_FW_MES, AMDGPU_INFO_FW_MES_KIQ,
    AMDGPU_INFO_FW_SDMA, AMDGPU_INFO_FW_SMC, AMDGPU_INFO_FW_SOS, AMDGPU_INFO_FW_TA,
    AMDGPU_INFO_FW_TOC, AMDGPU_INFO_FW_UVD, AMDGPU_INFO_FW_VCE, AMDGPU_INFO_FW_VCN,
    AMDGPU_INFO_FW_VERSION, AMDGPU_INFO_FW_VPE, AMDGPU_INFO_GDS_CONFIG, AMDGPU_INFO_GPUVM_FAULT,
    AMDGPU_INFO_GTT_USAGE, AMDGPU_INFO_HW_IP_COUNT, AMDGPU_INFO_HW_IP_INFO, AMDGPU_INFO_MAX_IBS,
    AMDGPU_INFO_MEMORY, AMDGPU_INFO_NUM_BYTES_MOVED, AMDGPU_INFO_NUM_EVICTIONS,
    AMDGPU_INFO_NUM_HANDLES, AMDGPU_INFO_NUM_VRAM_CPU_PAGE_FAULTS,
    AMDGPU_INFO_RAS_ENABLED_FEATURES, AMDGPU_INFO_READ_MMR_REG, AMDGPU_INFO_SENSOR,
    AMDGPU_INFO_SENSOR_GFX_MCLK, AMDGPU_INFO_SENSOR_GFX_SCLK, AMDGPU_INFO_SENSOR_GPU_AVG_POWER,
    AMDGPU_INFO_SENSOR_GPU_INPUT_POWER, AMDGPU_INFO_SENSOR_GPU_LOAD, AMDGPU_INFO_SENSOR_GPU_TEMP,
    AMDGPU_INFO_SENSOR_PEAK_PSTATE_GFX_MCLK, AMDGPU_INFO_SENSOR_PEAK_PSTATE_GFX_SCLK,
    AMDGPU_INFO_SENSOR_STABLE_PSTATE_GFX_MCLK, AMDGPU_INFO_SENSOR_STABLE_PSTATE_GFX_SCLK,
    AMDGPU_INFO_SENSOR_VDDGFX, AMDGPU_INFO_SENSOR_VDDNB, AMDGPU_INFO_TIMESTAMP,
    AMDGPU_INFO_UQ_FW_AREAS, AMDGPU_INFO_VBIOS, AMDGPU_INFO_VBIOS_IMAGE, AMDGPU_INFO_VBIOS_INFO,
    AMDGPU_INFO_VBIOS_SIZE, AMDGPU_INFO_VCE_CLOCK_TABLE, AMDGPU_INFO_VIDEO_CAPS,
    AMDGPU_INFO_VIDEO_CAPS_DECODE, AMDGPU_INFO_VIDEO_CAPS_ENCODE, AMDGPU_INFO_VIS_VRAM_USAGE,
    AMDGPU_INFO_VRAM_GTT, AMDGPU_INFO_VRAM_LOST_COUNTER, AMDGPU_INFO_VRAM_USAGE, DrmAmdgpuInfo,
    DrmAmdgpuInfoBindgenTy1BindgenTy3, DrmAmdgpuInfoDevice, DrmAmdgpuInfoFirmware,
    DrmAmdgpuInfoGds, DrmAmdgpuInfoGpuvmFault, DrmAmdgpuInfoHwIp, DrmAmdgpuInfoNumHandles,
    DrmAmdgpuInfoUqMetadata, DrmAmdgpuInfoVbios, DrmAmdgpuInfoVceClockTable,
    DrmAmdgpuInfoVideoCaps, DrmAmdgpuInfoVramGtt, DrmAmdgpuMemoryInfo, DrmAmdgpuQueryFw,
};

use crate::{Refusal, Use, is_valid_ip_type};

/// Linux `amdgpu_info_ioctl` in `drivers/gpu/drm/amd/amdgpu/amdgpu_kms.c` rejects
/// `AMDGPU_INFO_READ_MMR_REG` when `count > 128`.
pub const MAX_MMR_REGS: u32 = 128;

/// Upper bound on a VBIOS image read through `AMDGPU_INFO_VBIOS_IMAGE` (1 MiB).
pub const MAX_VBIOS_IMAGE_BYTES: u32 = 1024 * 1024;

const U32_SIZE: u32 = 4;
const U64_SIZE: u32 = 8;
const HW_IP_SIZE: u32 = 40;
const FW_SIZE: u32 = 8;
const GDS_SIZE: u32 = 32;
const VRAM_GTT_SIZE: u32 = 24;
const DEV_INFO_SIZE: u32 = 440;
const MEMORY_SIZE: u32 = 96;
const VCE_CLOCK_TABLE_SIZE: u32 = 104;
const VBIOS_INFO_SIZE: u32 = 200;
const NUM_HANDLES_SIZE: u32 = 8;
const VIDEO_CAPS_SIZE: u32 = 192;
const MAX_IBS_SIZE: u32 = AMDGPU_HW_IP_NUM * 4;
const GPUVM_FAULT_SIZE: u32 = 16;
const UQ_METADATA_SIZE: u32 = 16;

const _: () = {
    assert!(HW_IP_SIZE as usize == size_of::<DrmAmdgpuInfoHwIp>());
    assert!(FW_SIZE as usize == size_of::<DrmAmdgpuInfoFirmware>());
    assert!(GDS_SIZE as usize == size_of::<DrmAmdgpuInfoGds>());
    assert!(VRAM_GTT_SIZE as usize == size_of::<DrmAmdgpuInfoVramGtt>());
    assert!(DEV_INFO_SIZE as usize == size_of::<DrmAmdgpuInfoDevice>());
    assert!(MEMORY_SIZE as usize == size_of::<DrmAmdgpuMemoryInfo>());
    assert!(VCE_CLOCK_TABLE_SIZE as usize == size_of::<DrmAmdgpuInfoVceClockTable>());
    assert!(VBIOS_INFO_SIZE as usize == size_of::<DrmAmdgpuInfoVbios>());
    assert!(NUM_HANDLES_SIZE as usize == size_of::<DrmAmdgpuInfoNumHandles>());
    assert!(VIDEO_CAPS_SIZE as usize == size_of::<DrmAmdgpuInfoVideoCaps>());
    assert!(GPUVM_FAULT_SIZE as usize == size_of::<DrmAmdgpuInfoGpuvmFault>());
    assert!(UQ_METADATA_SIZE as usize == size_of::<DrmAmdgpuInfoUqMetadata>());
};

/// Metadata of one `AMDGPU_INFO` query id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Query {
    /// The `AMDGPU_INFO_*` identifier.
    pub id: u32,
    /// Stable snake-case name of the query.
    pub name: &'static str,
    /// Maximum return buffer size in bytes for fixed-size queries, or `0` for dynamic ones.
    pub max_size: u32,
}

/// Every known `AMDGPU_INFO` query.
pub const QUERIES: &[Query] = &[
    Query {
        id: AMDGPU_INFO_ACCEL_WORKING,
        name: "accel_working",
        max_size: U32_SIZE,
    },
    Query {
        id: AMDGPU_INFO_CRTC_FROM_ID,
        name: "crtc_from_id",
        max_size: U32_SIZE,
    },
    Query {
        id: AMDGPU_INFO_HW_IP_INFO,
        name: "hw_ip_info",
        max_size: HW_IP_SIZE,
    },
    Query {
        id: AMDGPU_INFO_HW_IP_COUNT,
        name: "hw_ip_count",
        max_size: U32_SIZE,
    },
    Query {
        id: AMDGPU_INFO_TIMESTAMP,
        name: "timestamp",
        max_size: U64_SIZE,
    },
    Query {
        id: AMDGPU_INFO_FW_VERSION,
        name: "fw_version",
        max_size: FW_SIZE,
    },
    Query {
        id: AMDGPU_INFO_NUM_BYTES_MOVED,
        name: "num_bytes_moved",
        max_size: U64_SIZE,
    },
    Query {
        id: AMDGPU_INFO_VRAM_USAGE,
        name: "vram_usage",
        max_size: U64_SIZE,
    },
    Query {
        id: AMDGPU_INFO_GTT_USAGE,
        name: "gtt_usage",
        max_size: U64_SIZE,
    },
    Query {
        id: AMDGPU_INFO_GDS_CONFIG,
        name: "gds_config",
        max_size: GDS_SIZE,
    },
    Query {
        id: AMDGPU_INFO_VRAM_GTT,
        name: "vram_gtt",
        max_size: VRAM_GTT_SIZE,
    },
    Query {
        id: AMDGPU_INFO_READ_MMR_REG,
        name: "read_mmr_reg",
        max_size: 0,
    },
    Query {
        id: AMDGPU_INFO_DEV_INFO,
        name: "dev_info",
        max_size: DEV_INFO_SIZE,
    },
    Query {
        id: AMDGPU_INFO_VIS_VRAM_USAGE,
        name: "vis_vram_usage",
        max_size: U64_SIZE,
    },
    Query {
        id: AMDGPU_INFO_NUM_EVICTIONS,
        name: "num_evictions",
        max_size: U64_SIZE,
    },
    Query {
        id: AMDGPU_INFO_MEMORY,
        name: "memory",
        max_size: MEMORY_SIZE,
    },
    Query {
        id: AMDGPU_INFO_VCE_CLOCK_TABLE,
        name: "vce_clock_table",
        max_size: VCE_CLOCK_TABLE_SIZE,
    },
    Query {
        id: AMDGPU_INFO_VBIOS,
        name: "vbios",
        max_size: 0,
    },
    Query {
        id: AMDGPU_INFO_NUM_HANDLES,
        name: "num_handles",
        max_size: NUM_HANDLES_SIZE,
    },
    Query {
        id: AMDGPU_INFO_SENSOR,
        name: "sensor",
        max_size: U32_SIZE,
    },
    Query {
        id: AMDGPU_INFO_NUM_VRAM_CPU_PAGE_FAULTS,
        name: "num_vram_cpu_page_faults",
        max_size: U64_SIZE,
    },
    Query {
        id: AMDGPU_INFO_VRAM_LOST_COUNTER,
        name: "vram_lost_counter",
        max_size: U32_SIZE,
    },
    Query {
        id: AMDGPU_INFO_RAS_ENABLED_FEATURES,
        name: "ras_enabled_features",
        max_size: U64_SIZE,
    },
    Query {
        id: AMDGPU_INFO_VIDEO_CAPS,
        name: "video_caps",
        max_size: VIDEO_CAPS_SIZE,
    },
    Query {
        id: AMDGPU_INFO_MAX_IBS,
        name: "max_ibs",
        max_size: MAX_IBS_SIZE,
    },
    Query {
        id: AMDGPU_INFO_GPUVM_FAULT,
        name: "gpuvm_fault",
        max_size: GPUVM_FAULT_SIZE,
    },
    Query {
        id: AMDGPU_INFO_UQ_FW_AREAS,
        name: "uq_fw_areas",
        max_size: UQ_METADATA_SIZE,
    },
];

/// Looks up the metadata for `AMDGPU_INFO` query `id`.
#[must_use]
pub fn query(id: u32) -> Option<&'static Query> {
    QUERIES.iter().find(|entry| entry.id == id)
}

const fn is_valid_fw_type(fw_type: u32) -> bool {
    matches!(
        fw_type,
        AMDGPU_INFO_FW_VCE
            | AMDGPU_INFO_FW_UVD
            | AMDGPU_INFO_FW_GMC
            | AMDGPU_INFO_FW_GFX_ME
            | AMDGPU_INFO_FW_GFX_PFP
            | AMDGPU_INFO_FW_GFX_CE
            | AMDGPU_INFO_FW_GFX_RLC
            | AMDGPU_INFO_FW_GFX_MEC
            | AMDGPU_INFO_FW_SMC
            | AMDGPU_INFO_FW_SDMA
            | AMDGPU_INFO_FW_SOS
            | AMDGPU_INFO_FW_ASD
            | AMDGPU_INFO_FW_VCN
            | AMDGPU_INFO_FW_GFX_RLC_RESTORE_LIST_CNTL
            | AMDGPU_INFO_FW_GFX_RLC_RESTORE_LIST_GPM_MEM
            | AMDGPU_INFO_FW_GFX_RLC_RESTORE_LIST_SRM_MEM
            | AMDGPU_INFO_FW_DMCU
            | AMDGPU_INFO_FW_TA
            | AMDGPU_INFO_FW_DMCUB
            | AMDGPU_INFO_FW_TOC
            | AMDGPU_INFO_FW_CAP
            | AMDGPU_INFO_FW_GFX_RLCP
            | AMDGPU_INFO_FW_GFX_RLCV
            | AMDGPU_INFO_FW_MES_KIQ
            | AMDGPU_INFO_FW_MES
            | AMDGPU_INFO_FW_IMU
            | AMDGPU_INFO_FW_VPE
    )
}

const fn is_valid_sensor(sensor: u32) -> bool {
    matches!(
        sensor,
        AMDGPU_INFO_SENSOR_GFX_SCLK
            | AMDGPU_INFO_SENSOR_GFX_MCLK
            | AMDGPU_INFO_SENSOR_GPU_TEMP
            | AMDGPU_INFO_SENSOR_GPU_LOAD
            | AMDGPU_INFO_SENSOR_GPU_AVG_POWER
            | AMDGPU_INFO_SENSOR_VDDNB
            | AMDGPU_INFO_SENSOR_VDDGFX
            | AMDGPU_INFO_SENSOR_STABLE_PSTATE_GFX_SCLK
            | AMDGPU_INFO_SENSOR_STABLE_PSTATE_GFX_MCLK
            | AMDGPU_INFO_SENSOR_PEAK_PSTATE_GFX_SCLK
            | AMDGPU_INFO_SENSOR_PEAK_PSTATE_GFX_MCLK
            | AMDGPU_INFO_SENSOR_GPU_INPUT_POWER
    )
}

pub(crate) struct Info;

impl Walk for Info {
    type Struct = DrmAmdgpuInfo;

    fn selector(s: &DrmAmdgpuInfo) -> Option<u32> {
        Some(s.query)
    }

    fn walk<V: Visitor>(s: &mut DrmAmdgpuInfo, v: &mut V) -> Result<(), V::Error> {
        let Some(entry) = query(s.query) else {
            return v.deny(&Refusal::UnknownQuery);
        };
        let max_size = walk_union_input(s, v, entry.max_size)?;
        v.uses(Use::InfoQuery(s.query))?;
        if entry.max_size != 0 {
            s.return_size = s.return_size.min(max_size);
        } else if s.return_size > max_size {
            return v.deny(&Refusal::QuerySize);
        }
        v.blob(&mut s.return_pointer, s.return_size, Dir::Out)?;
        v.scalar(&mut s.return_size)?;
        v.scalar(&mut s.query)
    }
}

fn walk_union_input<V: Visitor>(
    s: &mut DrmAmdgpuInfo,
    v: &mut V,
    fixed_max: u32,
) -> Result<u32, V::Error> {
    let words = &mut s.anon_1.bindgen_union_field;
    match s.query {
        AMDGPU_INFO_CRTC_FROM_ID => {
            let [id, pad, tail @ ..] = words;
            v.scalar(id)?;
            v.reserved(pad)?;
            v.reserved(tail)?;
            Ok(fixed_max)
        }
        AMDGPU_INFO_HW_IP_INFO | AMDGPU_INFO_HW_IP_COUNT | AMDGPU_INFO_NUM_HANDLES => {
            let [ip_type, ip_instance, tail @ ..] = words;
            if !is_valid_ip_type(*ip_type) {
                v.deny(&Refusal::UnknownIpType)?;
                return Ok(0);
            }
            v.scalar(ip_type)?;
            v.scalar(ip_instance)?;
            v.reserved(tail)?;
            Ok(fixed_max)
        }
        AMDGPU_INFO_UQ_FW_AREAS => {
            let [ip_type, ip_instance, tail @ ..] = words;
            // `amdgpu_info_ioctl` (`AMDGPU_INFO_UQ_FW_AREAS`) in
            // drivers/gpu/drm/amd/amdgpu/amdgpu_kms.c of Linux 7.4-rc7 handles only GFX, COMPUTE,
            // and DMA, returning EINVAL for all other IP types, checked 2026-12-15.
            if !matches!(
                *ip_type,
                AMDGPU_HW_IP_GFX | AMDGPU_HW_IP_COMPUTE | AMDGPU_HW_IP_DMA
            ) {
                v.deny(&Refusal::UnknownIpType)?;
                return Ok(0);
            }
            v.scalar(ip_type)?;
            v.scalar(ip_instance)?;
            v.reserved(tail)?;
            Ok(fixed_max)
        }
        AMDGPU_INFO_READ_MMR_REG => {
            let mmr: &mut DrmAmdgpuInfoBindgenTy1BindgenTy3 = zerocopy::transmute_mut!(words);
            if mmr.count == 0 || mmr.count > MAX_MMR_REGS {
                v.deny(&Refusal::QuerySize)?;
                return Ok(0);
            }
            let max_size = mmr.count * 4;
            v.scalar(&mut mmr.dword_offset)?;
            v.scalar(&mut mmr.count)?;
            v.scalar(&mut mmr.instance)?;
            v.must_be_zero(&mmr.flags)?;
            Ok(max_size)
        }
        AMDGPU_INFO_FW_VERSION => {
            let fw: &mut DrmAmdgpuQueryFw = zerocopy::transmute_mut!(words);
            if !is_valid_fw_type(fw.fw_type) {
                v.deny(&Refusal::UnknownValue)?;
                return Ok(0);
            }
            v.scalar(&mut fw.fw_type)?;
            v.scalar(&mut fw.ip_instance)?;
            v.scalar(&mut fw.index)?;
            v.reserved(&fw.pad)?;
            Ok(fixed_max)
        }
        AMDGPU_INFO_VBIOS => walk_vbios_input(words, v),
        AMDGPU_INFO_SENSOR => {
            let [sensor, tail @ ..] = words;
            if !is_valid_sensor(*sensor) {
                v.deny(&Refusal::UnknownValue)?;
                return Ok(0);
            }
            v.scalar(sensor)?;
            v.reserved(tail)?;
            Ok(fixed_max)
        }
        AMDGPU_INFO_VIDEO_CAPS => {
            let [cap, tail @ ..] = words;
            if !matches!(
                *cap,
                AMDGPU_INFO_VIDEO_CAPS_DECODE | AMDGPU_INFO_VIDEO_CAPS_ENCODE
            ) {
                v.deny(&Refusal::UnknownValue)?;
                return Ok(0);
            }
            v.scalar(cap)?;
            v.reserved(tail)?;
            Ok(fixed_max)
        }
        _ => {
            v.reserved(words)?;
            Ok(fixed_max)
        }
    }
}

fn walk_vbios_input<V: Visitor>(words: &mut [u32; 4], v: &mut V) -> Result<u32, V::Error> {
    let [vbios_type, offset, tail @ ..] = words;
    let max_size = match *vbios_type {
        AMDGPU_INFO_VBIOS_SIZE => {
            v.scalar(vbios_type)?;
            v.must_be_zero(offset)?;
            U32_SIZE
        }
        AMDGPU_INFO_VBIOS_IMAGE => {
            v.scalar(vbios_type)?;
            v.scalar(offset)?;
            MAX_VBIOS_IMAGE_BYTES
        }
        AMDGPU_INFO_VBIOS_INFO => {
            v.scalar(vbios_type)?;
            v.must_be_zero(offset)?;
            VBIOS_INFO_SIZE
        }
        _ => {
            v.deny(&Refusal::UnknownValue)?;
            0
        }
    };
    v.reserved(tail)?;
    Ok(max_size)
}
