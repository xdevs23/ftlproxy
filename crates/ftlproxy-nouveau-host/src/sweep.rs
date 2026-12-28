// SPDX-License-Identifier: GPL-3.0-only

//! The calls that describe a device of nouveau: each parameter of `GETPARAM` that does not change
//! while the device runs, `GET_ZCULL_INFO`, and the information of an `NVIF` device object, which
//! the sweep creates for the call and deletes after it.

use ftlproxy_host_driver::SessionCall;
use ftlproxy_nouveau::nr::{GET_ZCULL_INFO, GETPARAM, NVIF};
use ftlproxy_nouveau::param::{PARAMS, Param};
use ftlproxy_uapi_nouveau::nvif::{
    NV_DEVICE, NV_DEVICE_V0_INFO, NVIF_IOCTL_V0_DEL, NVIF_IOCTL_V0_MTHD, NVIF_IOCTL_V0_NEW,
    NVIF_IOCTL_V0_OWNER_ANY, NVIF_IOCTL_V0_ROUTE_NVIF, NvDeviceInfoV0, NvifIoctlMthdV0,
    NvifIoctlNewV0, NvifIoctlV0,
};
use ftlproxy_uapi_nouveau::{
    DrmNouveauGetZcullInfo, DrmNouveauGetparam, NOUVEAU_GETPARAM_PTIMER_TIME,
    NOUVEAU_GETPARAM_VRAM_USED,
};
use zerocopy::{FromZeros, IntoBytes};

pub(crate) mod report;

/// The parameters whose values change while the device runs: its clock and its memory in use.
const READINGS: [u32; 2] = [NOUVEAU_GETPARAM_PTIMER_TIME, NOUVEAU_GETPARAM_VRAM_USED];

/// The value with which the sweep names the device object that it creates.
const DEVICE_OBJECT: u64 = 1;

pub(crate) fn device_params() -> impl Iterator<Item = Param> {
    PARAMS
        .into_iter()
        .filter(|param| !READINGS.contains(&param.id))
}

pub(crate) fn run(call: &mut SessionCall<'_>) {
    let params = device_params().map(|param| {
        let args = DrmNouveauGetparam {
            param: param.id.into(),
            value: 0,
        };
        (GETPARAM, args.as_bytes().to_vec())
    });
    let zcull = (
        GET_ZCULL_INFO,
        DrmNouveauGetZcullInfo::default().as_bytes().to_vec(),
    );
    let device = device_info_calls().map(|args| (NVIF, args));
    for (nr, args) in params.chain([zcull]).chain(device) {
        if call(nr, &args, &[]).is_none() {
            return;
        }
    }
}

/// The `NVIF` calls that create a device object, read its information and delete it.
pub(crate) fn device_info_calls() -> [Vec<u8>; 3] {
    let new = NvifIoctlNewV0 {
        object: DEVICE_OBJECT,
        oclass: NV_DEVICE,
        ..NvifIoctlNewV0::default()
    };
    let info = NvifIoctlMthdV0 {
        method: NV_DEVICE_V0_INFO,
        ..NvifIoctlMthdV0::default()
    };
    [
        nvif_call(NVIF_IOCTL_V0_NEW, 0, &[new.as_bytes()]),
        nvif_call(
            NVIF_IOCTL_V0_MTHD,
            DEVICE_OBJECT,
            &[info.as_bytes(), NvDeviceInfoV0::new_zeroed().as_bytes()],
        ),
        nvif_call(NVIF_IOCTL_V0_DEL, DEVICE_OBJECT, &[]),
    ]
}

fn nvif_call(type_: u8, object: u64, data: &[&[u8]]) -> Vec<u8> {
    let header = NvifIoctlV0 {
        type_,
        owner: NVIF_IOCTL_V0_OWNER_ANY,
        route: NVIF_IOCTL_V0_ROUTE_NVIF,
        object,
        ..NvifIoctlV0::default()
    };
    [header.as_bytes()]
        .into_iter()
        .chain(data.iter().copied())
        .flatten()
        .copied()
        .collect()
}
