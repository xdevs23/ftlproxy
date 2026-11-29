// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use ftlproxy_host_driver::sweep::{JsonPointer, Recorded, Replied};
use ftlproxy_uapi_xe::{
    DRM_XE_DEVICE_QUERY_CONFIG, DRM_XE_DEVICE_QUERY_ENGINE_CYCLES, DRM_XE_DEVICE_QUERY_ENGINES,
    DRM_XE_DEVICE_QUERY_EU_STALL, DRM_XE_DEVICE_QUERY_GT_LIST, DRM_XE_DEVICE_QUERY_GT_TOPOLOGY,
    DRM_XE_DEVICE_QUERY_HWCONFIG, DRM_XE_DEVICE_QUERY_MEM_REGIONS, DRM_XE_DEVICE_QUERY_OA_UNITS,
    DRM_XE_DEVICE_QUERY_PXP_STATUS, DRM_XE_DEVICE_QUERY_UC_FW_VERSION, DRM_XE_QUERY_CONFIG_FLAGS,
    DRM_XE_QUERY_CONFIG_MAX_EXEC_QUEUE_PRIORITY, DRM_XE_QUERY_CONFIG_MIN_ALIGNMENT,
    DRM_XE_QUERY_CONFIG_REV_AND_DEVICE_ID, DRM_XE_QUERY_CONFIG_VA_BITS, DrmXeDeviceQuery,
    DrmXeEngineClassInstance, DrmXeOaUnit, DrmXeQueryConfig, DrmXeQueryEngineCycles,
    DrmXeQueryEuStall, DrmXeQueryOaUnits, DrmXeQueryPxpStatus, DrmXeQueryTopologyMask,
    DrmXeQueryUcFwVersion,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment::Segments;
use ftlproxy_xe::nr::DEVICE_QUERY;
use ftlproxy_xe::query::{self, listed};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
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
    size: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    errno: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    calls: Vec<CallReport>,
}

impl QueryReport {
    fn data_at(&self, at: &JsonPointer) -> Vec<(JsonPointer, &Value)> {
        let data = self.data.iter().map(|data| (at.child("data"), data));
        let calls = self.calls.iter().enumerate().filter_map(|(index, call)| {
            let Outcome::Data(data) = &call.outcome else {
                return None;
            };
            Some((at.child("calls").child(index).child("data"), data))
        });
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
    for call in calls.iter().filter(|call| call.nr == DEVICE_QUERY) {
        record(&mut report, call);
    }
    serde_json::to_value(report).expect("the reports of the queries are keyed by their names")
}

fn record(report: &mut Report, call: &Recorded) {
    let returned = match &call.reply {
        Replied::Returned { args, segments } => Some((args, segments)),
        Replied::Failed { .. } | Replied::Refused { .. } | Replied::Lost => None,
    };
    let errno = call.reply.errno().map(Errno::get);
    let Ok(args) = DrmXeDeviceQuery::read_from_bytes(&call.args) else {
        report.unreadable.push(UnreadableCall {
            args: hex(&call.args),
            errno,
        });
        return;
    };
    let report = report.queries.entry(name(args.query)).or_default();
    if args.size == 0 {
        report.size = returned
            .and_then(|(args, _)| DrmXeDeviceQuery::read_from_bytes(args).ok())
            .map(|args| args.size);
        report.errno = errno;
        return;
    }
    let outcome = match (errno, returned.and_then(|(_, list)| first(list))) {
        (Some(errno), _) => Outcome::Errno(errno),
        (None, Some(data)) => Outcome::Data(data_of(args.query, &data)),
        (None, None) => Outcome::NoData,
    };
    match first(&call.segments) {
        Some(input) => report.calls.push(CallReport {
            input: input_of(args.query, &input),
            outcome,
        }),
        None => match outcome {
            Outcome::Data(data) => report.data = Some(data),
            Outcome::Errno(errno) => report.errno = Some(errno),
            Outcome::NoData => {}
        },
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
    query::query(id).map_or_else(|| format!("query {id}"), |query| query.name.into())
}

pub(crate) fn guest_rewritten(report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
    let report = Report::deserialize(report)?;
    let mut pointers = BTreeSet::new();
    for rewrite in ftlproxy_xe::guest::REWRITES {
        let (DEVICE_QUERY, Some(query)) = (rewrite.operation.nr, rewrite.operation.selector) else {
            continue;
        };
        let name = name(query);
        let Some(query_report) = report.queries.get(&name) else {
            continue;
        };
        let changes = rewrite.changes;
        for (at, data) in query_report.data_at(&JsonPointer::default().child(&name)) {
            let items: Vec<JsonPointer> = match (changes.items, data) {
                (Some(select), Value::Array(items)) => (0..)
                    .zip(items)
                    .filter(|(_, item)| {
                        item.get(select.field).and_then(Value::as_u64) == Some(select.value)
                    })
                    .map(|(index, _): (usize, _)| at.child(index))
                    .collect(),
                (Some(_), _) => Vec::new(),
                (None, _) => vec![at],
            };
            for item in items {
                pointers.extend(changes.fields.iter().map(|field| item.child(field)));
            }
        }
    }
    Ok(pointers)
}

macro_rules! fields {
    ($value:expr, $($field:ident),+ $(; $($name:literal => $extra:expr),+)?) => {{
        let value = $value;
        json!({ $(stringify!($field): value.$field,)+ $($($name: $extra),+)? })
    }};
}

fn data_of(query: u32, data: &[u8]) -> Value {
    let decoded =
        match query {
            DRM_XE_DEVICE_QUERY_ENGINES => engines(data),
            DRM_XE_DEVICE_QUERY_MEM_REGIONS => mem_regions(data),
            DRM_XE_DEVICE_QUERY_CONFIG => config(data),
            DRM_XE_DEVICE_QUERY_GT_LIST => gt_list(data),
            DRM_XE_DEVICE_QUERY_HWCONFIG => Some(json!({
                "length": data.len(),
                "sha256": hex(&Sha256::digest(data)),
            })),
            DRM_XE_DEVICE_QUERY_GT_TOPOLOGY => gt_topology(data),
            DRM_XE_DEVICE_QUERY_ENGINE_CYCLES => DrmXeQueryEngineCycles::read_from_bytes(data)
                .ok()
                .map(|cycles| {
                    fields!(
                        cycles, clockid, width, engine_cycles, cpu_timestamp, cpu_delta;
                        "eci" => eci(cycles.eci)
                    )
                }),
            DRM_XE_DEVICE_QUERY_UC_FW_VERSION => DrmXeQueryUcFwVersion::read_from_bytes(data)
                .ok()
                .map(|version| {
                    fields!(
                        version, uc_type, branch_ver, major_ver, minor_ver, patch_ver
                    )
                }),
            DRM_XE_DEVICE_QUERY_OA_UNITS => oa_units(data),
            DRM_XE_DEVICE_QUERY_PXP_STATUS => DrmXeQueryPxpStatus::read_from_bytes(data)
                .ok()
                .map(|status| fields!(status, status, supported_session_types)),
            DRM_XE_DEVICE_QUERY_EU_STALL => eu_stall(data),
            _ => None,
        };
    decoded.unwrap_or_else(|| json!({ "hex": hex(data) }))
}

fn input_of(query: u32, input: &[u8]) -> Value {
    let decoded = match query {
        DRM_XE_DEVICE_QUERY_ENGINE_CYCLES => DrmXeQueryEngineCycles::read_from_bytes(input)
            .ok()
            .map(|cycles| json!({ "eci": eci(cycles.eci), "clockid": cycles.clockid })),
        DRM_XE_DEVICE_QUERY_UC_FW_VERSION => DrmXeQueryUcFwVersion::read_from_bytes(input)
            .ok()
            .map(|version| json!({ "uc_type": version.uc_type })),
        _ => None,
    };
    decoded.unwrap_or_else(|| json!({ "hex": hex(input) }))
}

fn eci(eci: DrmXeEngineClassInstance) -> Value {
    fields!(eci, engine_class, engine_instance, gt_id)
}

fn items<T: FromBytes>(bytes: &[u8], count: usize) -> Option<Vec<T>> {
    let items = bytes.get(..count.checked_mul(size_of::<T>())?)?;
    items
        .chunks_exact(size_of::<T>())
        .map(|item| T::read_from_bytes(item).ok())
        .collect()
}

fn engines(data: &[u8]) -> Option<Value> {
    Some(crate::query::engines(data).ok()?.map(eci).collect())
}

fn mem_regions(data: &[u8]) -> Option<Value> {
    let regions = crate::query::mem_regions(data).ok()?.map(|region| {
        fields!(
            region,
            mem_class,
            instance,
            min_page_size,
            total_size,
            used,
            cpu_visible_size,
            cpu_visible_used
        )
    });
    Some(regions.collect())
}

const CONFIG_PARAMS: [(u32, &str); 5] = [
    (DRM_XE_QUERY_CONFIG_REV_AND_DEVICE_ID, "rev_and_device_id"),
    (DRM_XE_QUERY_CONFIG_FLAGS, "flags"),
    (DRM_XE_QUERY_CONFIG_MIN_ALIGNMENT, "min_alignment"),
    (DRM_XE_QUERY_CONFIG_VA_BITS, "va_bits"),
    (
        DRM_XE_QUERY_CONFIG_MAX_EXEC_QUEUE_PRIORITY,
        "max_exec_queue_priority",
    ),
];

fn config(data: &[u8]) -> Option<Value> {
    let params = listed::<DrmXeQueryConfig, u64, _>(data, |header| header.num_params).ok()?;
    let mut config = Map::new();
    for (index, param) in (0..).zip(params) {
        let name = CONFIG_PARAMS
            .iter()
            .find(|(known, _)| *known == index)
            .map_or_else(|| format!("param {index}"), |(_, name)| (*name).into());
        let _none_for_a_new_index = config.insert(name, json!(param));
    }
    Some(Value::Object(config))
}

fn gt_list(data: &[u8]) -> Option<Value> {
    let gts = crate::query::gt_list(data).ok()?.map(|gt| {
        fields!(
            gt,
            type_,
            tile_id,
            gt_id,
            reference_clock,
            near_mem_regions,
            far_mem_regions,
            ip_ver_major,
            ip_ver_minor,
            ip_ver_rev
        )
    });
    Some(gts.collect())
}

fn gt_topology(mut data: &[u8]) -> Option<Value> {
    let mut masks = Vec::new();
    while !data.is_empty() {
        let (header, rest) = <DrmXeQueryTopologyMask>::read_from_prefix(data).ok()?;
        let mask = rest.get(..usize::try_from(header.num_bytes).ok()?)?;
        masks.push(fields!(header, gt_id, type_; "mask" => hex(mask)));
        data = &rest[mask.len()..];
    }
    Some(masks.into())
}

fn oa_units(data: &[u8]) -> Option<Value> {
    let (header, mut rest) = <DrmXeQueryOaUnits>::read_from_prefix(data).ok()?;
    let mut units = Vec::new();
    for _ in 0..header.num_oa_units {
        let (unit, after) = <DrmXeOaUnit>::read_from_prefix(rest).ok()?;
        let count = usize::try_from(unit.num_engines).ok()?;
        let engines: Vec<DrmXeEngineClassInstance> = items(after, count)?;
        let engines: Vec<Value> = engines.into_iter().map(eci).collect();
        units.push(fields!(
            unit,
            oa_unit_id,
            oa_unit_type,
            capabilities,
            oa_timestamp_freq,
            gt_id;
            "engines" => engines
        ));
        rest = &after[count * size_of::<DrmXeEngineClassInstance>()..];
    }
    Some(units.into())
}

fn eu_stall(data: &[u8]) -> Option<Value> {
    let (header, _) = <DrmXeQueryEuStall>::read_from_prefix(data).ok()?;
    let rates: Vec<u64> = listed(data, |header: &DrmXeQueryEuStall| header.num_sampling_rates)
        .ok()?
        .collect();
    Some(fields!(
        header, capabilities, record_size, per_xecore_buf_size;
        "sampling_rates" => rates
    ))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut hex, byte| {
        write!(hex, "{byte:02x}").expect("a String takes any text");
        hex
    })
}

#[cfg(test)]
mod tests;
