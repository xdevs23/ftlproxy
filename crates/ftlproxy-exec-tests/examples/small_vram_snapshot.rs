// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::{env, io};

use ftlproxy_exec_snapshot::{Origin, Snapshot, SnapshotDrm, SnapshotIdentity};
use ftlproxy_host_driver::sweep::{Recorded, Replied};
use ftlproxy_uapi::linux::{
    PCI_CLASS_PROG, PCI_DEVICE_ID, PCI_SUBSYSTEM_ID, PCI_SUBSYSTEM_VENDOR_ID, PCI_VENDOR_ID,
};
use ftlproxy_uapi_xe::{
    DRM_XE_DEVICE_QUERY_CONFIG, DRM_XE_DEVICE_QUERY_ENGINES, DRM_XE_DEVICE_QUERY_GT_LIST,
    DRM_XE_DEVICE_QUERY_GT_TOPOLOGY, DRM_XE_DEVICE_QUERY_HWCONFIG, DRM_XE_DEVICE_QUERY_MEM_REGIONS,
    DRM_XE_ENGINE_CLASS_COMPUTE, DRM_XE_ENGINE_CLASS_COPY, DRM_XE_ENGINE_CLASS_RENDER,
    DRM_XE_MEM_REGION_CLASS_SYSMEM, DRM_XE_MEM_REGION_CLASS_VRAM,
    DRM_XE_QUERY_CONFIG_FLAG_HAS_VRAM, DRM_XE_QUERY_CONFIG_FLAGS,
    DRM_XE_QUERY_CONFIG_MAX_EXEC_QUEUE_PRIORITY, DRM_XE_QUERY_CONFIG_MIN_ALIGNMENT,
    DRM_XE_QUERY_CONFIG_REV_AND_DEVICE_ID, DRM_XE_QUERY_CONFIG_VA_BITS, DRM_XE_QUERY_GT_TYPE_MAIN,
    DRM_XE_TOPO_DSS_COMPUTE, DRM_XE_TOPO_DSS_GEOMETRY, DRM_XE_TOPO_SIMD16_EU_PER_DSS,
    DrmXeDeviceQuery, DrmXeEngine, DrmXeEngineClassInstance, DrmXeGt, DrmXeMemRegion,
};
use ftlproxy_wire::{PciConfigHeader, segment};
use ftlproxy_xe::nr::DEVICE_QUERY;
use ftlproxy_xe_test_support::{counted_data, mem_regions_data, region};
use zerocopy::IntoBytes;

const INTEL: u16 = 0x8086;
const ARC_B580: u16 = 0xe20b;
const VGA_CONTROLLER: u32 = 0x03_00_00;
const ARC_B580_SUBSYSTEM: u16 = 0x1100;

const KIB: u64 = 1024;
const GIB: u64 = 1024 * 1024 * KIB;
const VIRTUAL_ADDRESS_BITS: u64 = 48;
const MAIN_GT: u16 = 0;

const DSS: u32 = 20;
const EUS_PER_DSS: u32 = 8;

// Mesa 26.2.5, src/intel/dev/intel_hwconfig_types.h `INTEL_HWCONFIG_MAX_NUM_EU_PER_DSS`, read
// 2026-11-24.
const HWCONFIG_MAX_NUM_EU_PER_DSS: u32 = 3;

fn main() -> io::Result<()> {
    let path = env::args_os().nth(1).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: small_vram_snapshot <file>",
        )
    })?;
    small_vram().write(path.as_ref())
}

fn small_vram() -> Snapshot {
    let queries = [
        (DRM_XE_DEVICE_QUERY_MEM_REGIONS, mem_regions()),
        (DRM_XE_DEVICE_QUERY_CONFIG, config()),
        (DRM_XE_DEVICE_QUERY_GT_LIST, gt_list()),
        (DRM_XE_DEVICE_QUERY_HWCONFIG, hwconfig()),
        (DRM_XE_DEVICE_QUERY_GT_TOPOLOGY, gt_topology()),
        (DRM_XE_DEVICE_QUERY_ENGINES, engines()),
    ];
    Snapshot {
        format: Snapshot::FORMAT,
        origin: Origin::Synthetic {
            description: "the configuration header and DRM version of an Intel Arc B580, with \
                          system memory and 64 KiB of VRAM in the MEM_REGIONS query, a main GT of \
                          graphics version 20 in the GT_LIST query, 20 DSS of 8 EUs in the \
                          GT_TOPOLOGY and HWCONFIG queries, a render, a copy and a compute engine \
                          in the ENGINES query, and the CONFIG query of a device with VRAM, as the \
                          only recorded calls"
                .into(),
        },
        identity: SnapshotIdentity {
            pci_config: pci_config(),
            drm: SnapshotDrm {
                major: 1,
                minor: 1,
                patch: 0,
                name: "xe".into(),
                date: "0".into(),
                desc: "Intel Xe2 Graphics".into(),
            },
        },
        calls: queries
            .iter()
            .flat_map(|(id, data)| query_calls(*id, data))
            .collect(),
    }
}

fn pci_config() -> PciConfigHeader {
    let mut header = PciConfigHeader([0; _]);
    let mut put = |offset: u32, bytes: &[u8]| {
        let at = usize::try_from(offset).unwrap();
        header.0[at..at + bytes.len()].copy_from_slice(bytes);
    };
    put(PCI_VENDOR_ID, &INTEL.to_le_bytes());
    put(PCI_DEVICE_ID, &ARC_B580.to_le_bytes());
    put(PCI_CLASS_PROG, &VGA_CONTROLLER.to_le_bytes()[..3]);
    put(PCI_SUBSYSTEM_VENDOR_ID, &INTEL.to_le_bytes());
    put(PCI_SUBSYSTEM_ID, &ARC_B580_SUBSYSTEM.to_le_bytes());
    header
}

fn query_calls(id: u32, data: &[u8]) -> [Recorded; 2] {
    let for_size = DrmXeDeviceQuery {
        query: id,
        ..Default::default()
    };
    let for_data = DrmXeDeviceQuery {
        size: u32::try_from(data.len()).unwrap(),
        ..for_size
    };
    let mut returned = Vec::new();
    segment::append(&mut returned, data).unwrap();
    [
        Recorded {
            nr: DEVICE_QUERY,
            args: for_size.as_bytes().to_vec(),
            segments: Vec::new(),
            reply: Replied::Returned {
                args: for_data.as_bytes().to_vec(),
                segments: Vec::new(),
            },
        },
        Recorded {
            nr: DEVICE_QUERY,
            args: for_data.as_bytes().to_vec(),
            segments: Vec::new(),
            reply: Replied::Returned {
                args: for_data.as_bytes().to_vec(),
                segments: returned,
            },
        },
    ]
}

fn mem_regions() -> Vec<u8> {
    let sysmem = DrmXeMemRegion {
        cpu_visible_size: 0,
        ..region(DRM_XE_MEM_REGION_CLASS_SYSMEM, 0, GIB, 0)
    };
    let vram = region(DRM_XE_MEM_REGION_CLASS_VRAM, 1, 64 * KIB, 0);
    mem_regions_data(&[sysmem, vram])
}

fn config() -> Vec<u8> {
    let mut info = [0u64; DRM_XE_QUERY_CONFIG_MAX_EXEC_QUEUE_PRIORITY as usize + 1];
    info[DRM_XE_QUERY_CONFIG_REV_AND_DEVICE_ID as usize] = u64::from(ARC_B580);
    info[DRM_XE_QUERY_CONFIG_FLAGS as usize] = u64::from(DRM_XE_QUERY_CONFIG_FLAG_HAS_VRAM);
    info[DRM_XE_QUERY_CONFIG_MIN_ALIGNMENT as usize] = 64 * KIB;
    info[DRM_XE_QUERY_CONFIG_VA_BITS as usize] = VIRTUAL_ADDRESS_BITS;
    counted_data(&info)
}

fn gt_list() -> Vec<u8> {
    let main = DrmXeGt {
        type_: u16_field(DRM_XE_QUERY_GT_TYPE_MAIN),
        gt_id: MAIN_GT,
        ip_ver_major: 20,
        ..Default::default()
    };
    counted_data(&[main])
}

fn hwconfig() -> Vec<u8> {
    [HWCONFIG_MAX_NUM_EU_PER_DSS, 1, EUS_PER_DSS]
        .as_bytes()
        .to_vec()
}

fn gt_topology() -> Vec<u8> {
    let dss = ((1u128 << DSS) - 1).to_le_bytes();
    let eus = ((1u64 << EUS_PER_DSS) - 1).to_le_bytes();
    [
        (DRM_XE_TOPO_DSS_GEOMETRY, &dss[..]),
        (DRM_XE_TOPO_DSS_COMPUTE, &dss[..]),
        (DRM_XE_TOPO_SIMD16_EU_PER_DSS, &eus[..]),
    ]
    .into_iter()
    .flat_map(|(kind, mask)| {
        let len = u32::try_from(mask.len()).unwrap();
        [[MAIN_GT, u16_field(kind)].as_bytes(), len.as_bytes(), mask].concat()
    })
    .collect()
}

fn engines() -> Vec<u8> {
    let engine = |class| DrmXeEngine {
        instance: DrmXeEngineClassInstance {
            engine_class: u16_field(class),
            ..Default::default()
        },
        ..Default::default()
    };
    counted_data(&[
        engine(DRM_XE_ENGINE_CLASS_RENDER),
        engine(DRM_XE_ENGINE_CLASS_COPY),
        engine(DRM_XE_ENGINE_CLASS_COMPUTE),
    ])
}

fn u16_field(constant: u32) -> u16 {
    u16::try_from(constant).unwrap()
}
