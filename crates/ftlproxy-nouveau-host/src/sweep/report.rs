// SPDX-License-Identifier: GPL-3.0-only

//! The report of a sweep: what each parameter of `GETPARAM`, `GET_ZCULL_INFO` and the information
//! method of an `NVIF` device object returned.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;

use ftlproxy_host_driver::sweep::{JsonPointer, Recorded, Replied};
use ftlproxy_nouveau::nr::{GET_ZCULL_INFO, GETPARAM, NVIF};
use ftlproxy_nouveau::param::param;
use ftlproxy_uapi_nouveau::nvif::{
    NVIF_IOCTL_V0_MTHD, NvDeviceInfoV0, NvifIoctlMthdV0, NvifIoctlV0,
};
use ftlproxy_uapi_nouveau::{DrmNouveauGetZcullInfo, DrmNouveauGetparam};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zerocopy::FromBytes;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    params: BTreeMap<String, Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    zcull_info: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_info: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unreadable: Vec<UnreadableCall>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Outcome {
    Data(Value),
    Errno(u32),
    Malformed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UnreadableCall {
    nr: u32,
    args: Vec<u8>,
}

pub(crate) fn report(calls: &[Recorded]) -> Result<Value, serde_json::Error> {
    let params = calls.iter().filter(|call| call.nr == GETPARAM);
    let sent = |call: &Recorded| DrmNouveauGetparam::read_from_bytes(&call.args).ok();
    let report = Report {
        params: (params.clone())
            .filter_map(|call| {
                let name = param_name(sent(call)?.param);
                Some((name, outcome(&call.reply, param_value)))
            })
            .collect(),
        zcull_info: (calls.iter())
            .rfind(|call| call.nr == GET_ZCULL_INFO)
            .map(|call| outcome(&call.reply, zcull_info)),
        device_info: (calls.iter())
            .rfind(|call| call.nr == NVIF && nvif_type(&call.args) == Some(NVIF_IOCTL_V0_MTHD))
            .map(|call| outcome(&call.reply, device_info)),
        unreadable: params
            .filter(|call| sent(call).is_none())
            .map(|call| UnreadableCall {
                nr: call.nr,
                args: call.args.clone(),
            })
            .collect(),
    };
    serde_json::to_value(report)
}

/// The parts of `report` that the guest rewrites, which are none: the guest passes the replies of
/// the calls of the sweep through unchanged.
pub(crate) fn guest_rewritten(report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
    Report::deserialize(report).map(|_| BTreeSet::new())
}

fn param_name(id: u64) -> String {
    param(id).map_or_else(|| format!("param {id}"), |param| param.name.into())
}

fn outcome(reply: &Replied, data: fn(&[u8]) -> Option<Value>) -> Outcome {
    let returned = match reply {
        Replied::Returned { args, .. } => Some(args),
        Replied::Failed { .. } | Replied::Refused { .. } | Replied::Lost => None,
    };
    match (reply.errno(), returned.and_then(|args| data(args))) {
        (Some(errno), _) => Outcome::Errno(errno.get()),
        (None, Some(value)) => Outcome::Data(value),
        (None, None) => Outcome::Malformed,
    }
}

fn param_value(args: &[u8]) -> Option<Value> {
    DrmNouveauGetparam::read_from_bytes(args)
        .ok()
        .map(|returned| json!(returned.value))
}

fn zcull_info(args: &[u8]) -> Option<Value> {
    let info = DrmNouveauGetZcullInfo::read_from_bytes(args).ok()?;
    Some(json!({
        "width_align_pixels": info.width_align_pixels,
        "height_align_pixels": info.height_align_pixels,
        "pixel_squares_by_aliquots": info.pixel_squares_by_aliquots,
        "aliquot_total": info.aliquot_total,
        "zcull_region_byte_multiplier": info.zcull_region_byte_multiplier,
        "zcull_region_header_size": info.zcull_region_header_size,
        "zcull_subregion_header_size": info.zcull_subregion_header_size,
        "subregion_count": info.subregion_count,
        "subregion_width_align_pixels": info.subregion_width_align_pixels,
        "subregion_height_align_pixels": info.subregion_height_align_pixels,
        "ctxsw_size": info.ctxsw_size,
        "ctxsw_align": info.ctxsw_align,
    }))
}

fn nvif_type(args: &[u8]) -> Option<u8> {
    let (header, _) = NvifIoctlV0::read_from_prefix(args).ok()?;
    Some(header.type_)
}

/// The offset of the information of a device in the arguments of the call that reads it.
pub(crate) const DEVICE_INFO_AT: usize = size_of::<NvifIoctlV0>() + size_of::<NvifIoctlMthdV0>();

fn device_info(args: &[u8]) -> Option<Value> {
    let info = NvDeviceInfoV0::read_from_bytes(args.get(DEVICE_INFO_AT..)?).ok()?;
    let text = |bytes: &[u8]| {
        Some(
            CStr::from_bytes_until_nul(bytes)
                .ok()?
                .to_str()
                .ok()?
                .to_owned(),
        )
    };
    Some(json!({
        "platform": info.platform,
        "chipset": info.chipset,
        "revision": info.revision,
        "family": info.family,
        "ram_size": info.ram_size,
        "ram_user": info.ram_user,
        "chip": text(&info.chip)?,
        "name": text(&info.name)?,
    }))
}
