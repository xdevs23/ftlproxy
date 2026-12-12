// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_amdgpu::info;
use ftlproxy_amdgpu::nr::INFO;
use ftlproxy_host_driver::SessionCall;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_HW_IP_NUM, AMDGPU_INFO_ACCEL_WORKING, AMDGPU_INFO_DEV_INFO, AMDGPU_INFO_FW_ASD,
    AMDGPU_INFO_FW_DMCUB, AMDGPU_INFO_FW_GFX_CE, AMDGPU_INFO_FW_GFX_ME, AMDGPU_INFO_FW_GFX_MEC,
    AMDGPU_INFO_FW_GFX_PFP, AMDGPU_INFO_FW_GFX_RLC, AMDGPU_INFO_FW_GMC, AMDGPU_INFO_FW_IMU,
    AMDGPU_INFO_FW_MES, AMDGPU_INFO_FW_SDMA, AMDGPU_INFO_FW_SMC, AMDGPU_INFO_FW_SOS,
    AMDGPU_INFO_FW_UVD, AMDGPU_INFO_FW_VCE, AMDGPU_INFO_FW_VCN, AMDGPU_INFO_FW_VERSION,
    AMDGPU_INFO_FW_VPE, AMDGPU_INFO_GDS_CONFIG, AMDGPU_INFO_HW_IP_COUNT, AMDGPU_INFO_HW_IP_INFO,
    AMDGPU_INFO_MAX_IBS, AMDGPU_INFO_MEMORY, AMDGPU_INFO_RAS_ENABLED_FEATURES,
    AMDGPU_INFO_VIDEO_CAPS, AMDGPU_INFO_VIDEO_CAPS_DECODE, AMDGPU_INFO_VIDEO_CAPS_ENCODE,
    AMDGPU_INFO_VRAM_GTT, AMDGPU_INFO_VRAM_LOST_COUNTER, DrmAmdgpuInfo,
};
use ftlproxy_wire::segment::Segments;
use zerocopy::{FromBytes, IntoBytes};

pub(crate) mod report;

const SIMPLE_QUERIES: &[u32] = &[
    AMDGPU_INFO_ACCEL_WORKING,
    AMDGPU_INFO_DEV_INFO,
    AMDGPU_INFO_MEMORY,
    AMDGPU_INFO_VRAM_GTT,
    AMDGPU_INFO_GDS_CONFIG,
    AMDGPU_INFO_MAX_IBS,
    AMDGPU_INFO_VRAM_LOST_COUNTER,
    AMDGPU_INFO_RAS_ENABLED_FEATURES,
];

const FIRMWARE_TYPES: &[u32] = &[
    AMDGPU_INFO_FW_VCE,
    AMDGPU_INFO_FW_UVD,
    AMDGPU_INFO_FW_GMC,
    AMDGPU_INFO_FW_GFX_ME,
    AMDGPU_INFO_FW_GFX_PFP,
    AMDGPU_INFO_FW_GFX_CE,
    AMDGPU_INFO_FW_GFX_RLC,
    AMDGPU_INFO_FW_GFX_MEC,
    AMDGPU_INFO_FW_SMC,
    AMDGPU_INFO_FW_SDMA,
    AMDGPU_INFO_FW_SOS,
    AMDGPU_INFO_FW_ASD,
    AMDGPU_INFO_FW_VCN,
    AMDGPU_INFO_FW_DMCUB,
    AMDGPU_INFO_FW_MES,
    AMDGPU_INFO_FW_IMU,
    AMDGPU_INFO_FW_VPE,
];

pub(crate) fn run(call: &mut SessionCall<'_>) {
    for &query_id in SIMPLE_QUERIES {
        if !run_query(call, query_id, [0; 4]) {
            return;
        }
    }
    for ip_type in 0..AMDGPU_HW_IP_NUM {
        let Some(count) = run_query_u32(call, AMDGPU_INFO_HW_IP_COUNT, [ip_type, 0, 0, 0]) else {
            return;
        };
        for ip_instance in 0..count {
            if !run_query(call, AMDGPU_INFO_HW_IP_INFO, [ip_type, ip_instance, 0, 0]) {
                return;
            }
        }
    }
    for cap in [AMDGPU_INFO_VIDEO_CAPS_DECODE, AMDGPU_INFO_VIDEO_CAPS_ENCODE] {
        if !run_query(call, AMDGPU_INFO_VIDEO_CAPS, [cap, 0, 0, 0]) {
            return;
        }
    }
    for &fw_type in FIRMWARE_TYPES {
        if !run_query(call, AMDGPU_INFO_FW_VERSION, [fw_type, 0, 0, 0]) {
            return;
        }
    }
}

fn info_args(query_id: u32, words: [u32; 4]) -> DrmAmdgpuInfo {
    let return_size = info::query(query_id).map_or(0, |entry| entry.max_size);
    let mut args = DrmAmdgpuInfo {
        return_size,
        query: query_id,
        ..Default::default()
    };
    args.anon_1.bindgen_union_field = words;
    args
}

fn run_query(call: &mut SessionCall<'_>, query_id: u32, words: [u32; 4]) -> bool {
    let args = info_args(query_id, words);
    call(INFO, args.as_bytes(), &[]).is_some()
}

fn run_query_u32(call: &mut SessionCall<'_>, query_id: u32, words: [u32; 4]) -> Option<u32> {
    let args = info_args(query_id, words);
    let called = call(INFO, args.as_bytes(), &[])?;
    let Ok(mut returned) = called.result else {
        return Some(0);
    };
    let count = Segments::new(&mut returned)
        .next()
        .and_then(Result::ok)
        .and_then(|data| u32::read_from_bytes(data).ok())
        .unwrap_or(0);
    Some(count)
}
