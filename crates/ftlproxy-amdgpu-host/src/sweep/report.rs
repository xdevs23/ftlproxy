// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use ftlproxy_amdgpu::info;
use ftlproxy_amdgpu::nr::INFO;
use ftlproxy_host_driver::sweep::{JsonPointer, Recorded, Replied};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_HW_IP_NUM, AMDGPU_INFO_ACCEL_WORKING, AMDGPU_INFO_DEV_INFO, AMDGPU_INFO_FW_VERSION,
    AMDGPU_INFO_GDS_CONFIG, AMDGPU_INFO_HW_IP_COUNT, AMDGPU_INFO_HW_IP_INFO, AMDGPU_INFO_MAX_IBS,
    AMDGPU_INFO_MEMORY, AMDGPU_INFO_RAS_ENABLED_FEATURES, AMDGPU_INFO_VIDEO_CAPS,
    AMDGPU_INFO_VRAM_GTT, AMDGPU_INFO_VRAM_LOST_COUNTER, DrmAmdgpuHeapInfo, DrmAmdgpuInfo,
    DrmAmdgpuInfoDevice, DrmAmdgpuInfoFirmware, DrmAmdgpuInfoGds, DrmAmdgpuInfoHwIp,
    DrmAmdgpuInfoVideoCaps, DrmAmdgpuInfoVramGtt, DrmAmdgpuMemoryInfo,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment::Segments;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zerocopy::FromBytes;

#[derive(Default, Serialize, Deserialize)]
struct Report {
    #[serde(flatten)]
    queries: BTreeMap<String, QueryReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unreadable: Vec<UnreadableCall>,
}

#[derive(Serialize, Deserialize)]
struct UnreadableCall {
    args: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    errno: Option<u32>,
}

#[derive(Default, Serialize, Deserialize)]
struct QueryReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    errno: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    calls: Vec<CallReport>,
}

impl QueryReport {
    fn data_at(&self, at: &JsonPointer) -> Vec<JsonPointer> {
        let data = self.data.iter().map(|_| at.child("data"));
        let calls = self
            .calls
            .iter()
            .enumerate()
            .filter(|(_, call)| matches!(call.outcome, Outcome::Data(_)))
            .map(|(index, _)| at.child("calls").child(index).child("data"));
        data.chain(calls).collect()
    }
}

#[derive(Serialize, Deserialize)]
struct CallReport {
    input: Value,
    #[serde(flatten)]
    outcome: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Data(Value),
    Errno(u32),
    NoData,
}

pub(crate) fn report(calls: &[Recorded]) -> Value {
    let mut report = Report::default();
    for call in calls.iter().filter(|call| call.nr == INFO) {
        record(&mut report, call);
    }
    serde_json::to_value(report).expect("the reports of the queries are keyed by their names")
}

fn record(report: &mut Report, call: &Recorded) {
    let returned = match &call.reply {
        Replied::Returned { segments, .. } => Some(segments),
        Replied::Failed { .. } | Replied::Refused { .. } | Replied::Lost => None,
    };
    let errno = call.reply.errno().map(Errno::get);
    let Ok(args) = DrmAmdgpuInfo::read_from_bytes(&call.args) else {
        report.unreadable.push(UnreadableCall {
            args: hex(&call.args),
            errno,
        });
        return;
    };
    let entry = report.queries.entry(name(args.query)).or_default();
    let outcome = match (errno, returned.and_then(|list| first(list))) {
        (Some(errno), _) => Outcome::Errno(errno),
        (None, Some(data)) => Outcome::Data(data_of(args.query, &data)),
        (None, None) => Outcome::NoData,
    };
    if let Some(input) = input_of(&args) {
        entry.calls.push(CallReport { input, outcome });
    } else {
        match outcome {
            Outcome::Data(data) => entry.data = Some(data),
            Outcome::Errno(errno) => entry.errno = Some(errno),
            Outcome::NoData => {}
        }
    }
}

fn first(list: &[u8]) -> Option<Vec<u8>> {
    let mut list = list.to_vec();
    Segments::new(&mut list)
        .next()?
        .ok()
        .map(|bytes| bytes.to_vec())
}

fn name(id: u32) -> String {
    info::query(id).map_or_else(|| format!("query {id}"), |entry| entry.name.into())
}

pub(crate) fn guest_rewritten(report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
    let report = Report::deserialize(report)?;
    let mut pointers = BTreeSet::new();
    for rewrite in ftlproxy_amdgpu::guest::REWRITES {
        let (INFO, Some(query)) = (rewrite.operation.nr, rewrite.operation.selector) else {
            continue;
        };
        let query_name = name(query);
        let Some(query_report) = report.queries.get(&query_name) else {
            continue;
        };
        for at in query_report.data_at(&JsonPointer::default().child(&query_name)) {
            pointers.extend(rewrite.changes.paths.iter().map(|path| {
                path.iter()
                    .fold(at.clone(), |pointer, segment| pointer.child(segment))
            }));
        }
    }
    Ok(pointers)
}

fn input_of(args: &DrmAmdgpuInfo) -> Option<Value> {
    let words = args.anon_1.bindgen_union_field;
    match args.query {
        AMDGPU_INFO_HW_IP_INFO => Some(json!({ "type": words[0], "ip_instance": words[1] })),
        AMDGPU_INFO_HW_IP_COUNT | AMDGPU_INFO_VIDEO_CAPS => Some(json!({ "type": words[0] })),
        AMDGPU_INFO_FW_VERSION => Some(json!({
            "fw_type": words[0],
            "ip_instance": words[1],
            "index": words[2],
        })),
        _ => None,
    }
}

macro_rules! fields {
    ($value:expr, $($field:ident),+ $(; $($name:literal => $extra:expr),+)?) => {{
        let value = $value;
        json!({ $(stringify!($field): value.$field,)+ $($($name: $extra),+)? })
    }};
}

fn data_of(query: u32, data: &[u8]) -> Value {
    let decoded = match query {
        AMDGPU_INFO_ACCEL_WORKING | AMDGPU_INFO_HW_IP_COUNT | AMDGPU_INFO_VRAM_LOST_COUNTER => {
            u32::read_from_bytes(data).ok().map(|value| json!(value))
        }
        AMDGPU_INFO_RAS_ENABLED_FEATURES => {
            u64::read_from_bytes(data).ok().map(|value| json!(value))
        }
        AMDGPU_INFO_MEMORY => DrmAmdgpuMemoryInfo::read_from_bytes(data).ok().map(|info| {
            json!({
                "vram": heap(info.vram),
                "cpu_accessible_vram": heap(info.cpu_accessible_vram),
                "gtt": heap(info.gtt),
            })
        }),
        AMDGPU_INFO_VRAM_GTT => DrmAmdgpuInfoVramGtt::read_from_bytes(data)
            .ok()
            .map(|vg| fields!(vg, vram_size, vram_cpu_accessible_size, gtt_size)),
        AMDGPU_INFO_GDS_CONFIG => DrmAmdgpuInfoGds::read_from_bytes(data).ok().map(|gds| {
            fields!(
                gds,
                gds_gfx_partition_size,
                compute_partition_size,
                gds_total_size,
                gws_per_gfx_partition,
                gws_per_compute_partition,
                oa_per_gfx_partition,
                oa_per_compute_partition
            )
        }),
        AMDGPU_INFO_DEV_INFO => DrmAmdgpuInfoDevice::read_from_bytes(data)
            .ok()
            .as_ref()
            .map(dev_info),
        AMDGPU_INFO_HW_IP_INFO => DrmAmdgpuInfoHwIp::read_from_bytes(data).ok().map(|ip| {
            fields!(
                ip,
                hw_ip_version_major,
                hw_ip_version_minor,
                capabilities_flags,
                ib_start_alignment,
                ib_size_alignment,
                available_rings,
                ip_discovery_version,
                userq_num_slots
            )
        }),
        AMDGPU_INFO_VIDEO_CAPS => DrmAmdgpuInfoVideoCaps::read_from_bytes(data)
            .ok()
            .map(|caps| {
                let codecs: Vec<Value> = caps
                    .codec_info
                    .iter()
                    .map(|codec| {
                        fields!(
                            codec,
                            valid,
                            max_width,
                            max_height,
                            max_pixels_per_frame,
                            max_level
                        )
                    })
                    .collect();
                json!({ "codec_info": codecs })
            }),
        AMDGPU_INFO_FW_VERSION => DrmAmdgpuInfoFirmware::read_from_bytes(data)
            .ok()
            .map(|fw| fields!(fw, ver, feature)),
        AMDGPU_INFO_MAX_IBS => <[u32; AMDGPU_HW_IP_NUM as usize]>::read_from_bytes(data)
            .ok()
            .map(|ibs| json!(ibs)),
        _ => None,
    };
    decoded.unwrap_or_else(|| json!({ "hex": hex(data) }))
}

fn heap(info: DrmAmdgpuHeapInfo) -> Value {
    fields!(
        info,
        total_heap_size,
        usable_heap_size,
        heap_usage,
        max_allocation
    )
}

#[derive(Serialize)]
struct DevInfoReport {
    device_id: u32,
    chip_rev: u32,
    external_rev: u32,
    pci_rev: u32,
    family: u32,
    num_shader_engines: u32,
    num_shader_arrays_per_engine: u32,
    gpu_counter_freq: u32,
    max_engine_clock: u64,
    max_memory_clock: u64,
    cu_active_number: u32,
    enabled_rb_pipes_mask: u32,
    num_rb_pipes: u32,
    num_hw_gfx_contexts: u32,
    pcie_gen: u32,
    ids_flags: u64,
    virtual_address_offset: u64,
    virtual_address_max: u64,
    virtual_address_alignment: u32,
    pte_fragment_size: u32,
    gart_page_size: u32,
    ce_ram_size: u32,
    vram_type: u32,
    vram_bit_width: u32,
    vce_harvest_config: u32,
    gc_double_offchip_lds_buf: u32,
    wave_front_size: u32,
    num_shader_visible_vgprs: u32,
    num_cu_per_sh: u32,
    num_tcc_blocks: u32,
    pcie_num_lanes: u32,
    high_va_offset: u64,
    high_va_max: u64,
    tcc_disabled_mask: u64,
    min_engine_clock: u64,
    min_memory_clock: u64,
    tcp_cache_size: u32,
    num_sqc_per_wgp: u32,
    sqc_data_cache_size: u32,
    sqc_inst_cache_size: u32,
    gl1c_cache_size: u32,
    gl2c_cache_size: u32,
    mall_size: u64,
    enabled_rb_pipes_mask_hi: u32,
    shadow_size: u32,
    shadow_alignment: u32,
    csa_size: u32,
    csa_alignment: u32,
    userq_ip_mask: u32,
}

fn dev_info(info: &DrmAmdgpuInfoDevice) -> Value {
    let report = DevInfoReport {
        device_id: info.device_id,
        chip_rev: info.chip_rev,
        external_rev: info.external_rev,
        pci_rev: info.pci_rev,
        family: info.family,
        num_shader_engines: info.num_shader_engines,
        num_shader_arrays_per_engine: info.num_shader_arrays_per_engine,
        gpu_counter_freq: info.gpu_counter_freq,
        max_engine_clock: info.max_engine_clock,
        max_memory_clock: info.max_memory_clock,
        cu_active_number: info.cu_active_number,
        enabled_rb_pipes_mask: info.enabled_rb_pipes_mask,
        num_rb_pipes: info.num_rb_pipes,
        num_hw_gfx_contexts: info.num_hw_gfx_contexts,
        pcie_gen: info.pcie_gen,
        ids_flags: info.ids_flags,
        virtual_address_offset: info.virtual_address_offset,
        virtual_address_max: info.virtual_address_max,
        virtual_address_alignment: info.virtual_address_alignment,
        pte_fragment_size: info.pte_fragment_size,
        gart_page_size: info.gart_page_size,
        ce_ram_size: info.ce_ram_size,
        vram_type: info.vram_type,
        vram_bit_width: info.vram_bit_width,
        vce_harvest_config: info.vce_harvest_config,
        gc_double_offchip_lds_buf: info.gc_double_offchip_lds_buf,
        wave_front_size: info.wave_front_size,
        num_shader_visible_vgprs: info.num_shader_visible_vgprs,
        num_cu_per_sh: info.num_cu_per_sh,
        num_tcc_blocks: info.num_tcc_blocks,
        pcie_num_lanes: info.pcie_num_lanes,
        high_va_offset: info.high_va_offset,
        high_va_max: info.high_va_max,
        tcc_disabled_mask: info.tcc_disabled_mask,
        min_engine_clock: info.min_engine_clock,
        min_memory_clock: info.min_memory_clock,
        tcp_cache_size: info.tcp_cache_size,
        num_sqc_per_wgp: info.num_sqc_per_wgp,
        sqc_data_cache_size: info.sqc_data_cache_size,
        sqc_inst_cache_size: info.sqc_inst_cache_size,
        gl1c_cache_size: info.gl1c_cache_size,
        gl2c_cache_size: info.gl2c_cache_size,
        mall_size: info.mall_size,
        enabled_rb_pipes_mask_hi: info.enabled_rb_pipes_mask_hi,
        shadow_size: info.shadow_size,
        shadow_alignment: info.shadow_alignment,
        csa_size: info.csa_size,
        csa_alignment: info.csa_alignment,
        userq_ip_mask: info.userq_ip_mask,
    };
    serde_json::to_value(report).expect("device info fields serialize to JSON")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut hex, byte| {
        write!(hex, "{byte:02x}").expect("a String takes any text");
        hex
    })
}
