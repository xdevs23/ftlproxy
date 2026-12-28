// SPDX-License-Identifier: GPL-3.0-only

//! The calls that describe a device of nvidia-drm: `GET_DEV_INFO` and the queries of the fence and
//! dma-buf features, and the report of what they returned.

use std::collections::BTreeSet;

use ftlproxy_host_driver::SessionCall;
use ftlproxy_host_driver::sweep::{JsonPointer, Recorded, Replied};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nvidia::{
    DRM_IOCTL_NVIDIA_DMABUF_SUPPORTED, DRM_IOCTL_NVIDIA_FENCE_SUPPORTED,
    DRM_IOCTL_NVIDIA_GET_DEV_INFO, DrmNvidiaGetDevInfoParams,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zerocopy::{FromBytes, IntoBytes};

const GET_DEV_INFO: u32 = ioc_nr(DRM_IOCTL_NVIDIA_GET_DEV_INFO);
const FENCE_SUPPORTED: u32 = ioc_nr(DRM_IOCTL_NVIDIA_FENCE_SUPPORTED);
const DMABUF_SUPPORTED: u32 = ioc_nr(DRM_IOCTL_NVIDIA_DMABUF_SUPPORTED);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_info: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fence_supported: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dmabuf_supported: Option<Outcome>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Outcome {
    Data(Value),
    Errno(u32),
    Malformed,
}

pub(crate) fn run(call: &mut SessionCall<'_>) {
    let calls = [
        (
            GET_DEV_INFO,
            DrmNvidiaGetDevInfoParams::default().as_bytes().to_vec(),
        ),
        (FENCE_SUPPORTED, Vec::new()),
        (DMABUF_SUPPORTED, Vec::new()),
    ];
    for (nr, args) in calls {
        if call(nr, &args, &[]).is_none() {
            return;
        }
    }
}

pub(crate) fn report(calls: &[Recorded]) -> Result<Value, serde_json::Error> {
    let last = |nr: u32, data: fn(&[u8]) -> Option<Value>| {
        (calls.iter())
            .rfind(|call| call.nr == nr)
            .map(|call| outcome(&call.reply, data))
    };
    let report = Report {
        device_info: last(GET_DEV_INFO, device_info),
        fence_supported: last(FENCE_SUPPORTED, supported),
        dmabuf_supported: last(DMABUF_SUPPORTED, supported),
    };
    serde_json::to_value(report)
}

/// The parts of `report` that the guest rewrites: `primary_index` in `device_info`, which the
/// guest replaces with the index of its own card.
pub(crate) fn guest_rewritten(report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
    let report = Report::deserialize(report)?;
    let mut pointers = BTreeSet::new();
    if matches!(report.device_info, Some(Outcome::Data(_))) {
        pointers.extend([JsonPointer::default()
            .child("device_info")
            .child("data")
            .child("primary_index")]);
    }
    Ok(pointers)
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

fn device_info(args: &[u8]) -> Option<Value> {
    let info = DrmNvidiaGetDevInfoParams::read_from_bytes(args).ok()?;
    Some(json!({
        "gpu_id": info.gpu_id,
        "mig_device": info.mig_device,
        "primary_index": info.primary_index,
        "supports_alloc": info.supports_alloc,
        "generic_page_kind": info.generic_page_kind,
        "page_kind_generation": info.page_kind_generation,
        "sector_layout": info.sector_layout,
        "supports_sync_fd": info.supports_sync_fd,
        "supports_semsurf": info.supports_semsurf,
    }))
}

/// A feature query takes no argument and succeeds when the device has the feature.
fn supported(args: &[u8]) -> Option<Value> {
    args.is_empty().then_some(Value::Bool(true))
}
