// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;

use ftlproxy_host_driver::HostDriver;
use ftlproxy_host_driver::sweep::{Recorded, Replied, SweepReport};
use ftlproxy_nouveau::nr::{GET_ZCULL_INFO, GETPARAM, NVIF};
use ftlproxy_nouveau::param::PARAMS;
use ftlproxy_uapi_nouveau::nvif::{NVIF_IOCTL_V0_MTHD, NvDeviceInfoV0, NvifIoctlV0};
use ftlproxy_uapi_nouveau::{
    DrmNouveauGetZcullInfo, DrmNouveauGetparam, NOUVEAU_GETPARAM_CHIPSET_ID,
    NOUVEAU_GETPARAM_FB_SIZE, NOUVEAU_GETPARAM_PTIMER_TIME, NOUVEAU_GETPARAM_VRAM_USED,
};
use ftlproxy_wire::{Called, Errno};
use serde_json::json;
use zerocopy::{FromBytes, FromZeros, IntoBytes};

use crate::NouveauHost;
use crate::sweep::report::DEVICE_INFO_AT;
use crate::sweep::{device_info_calls, device_params};

/// The information of the device of [`sweep`].
fn info() -> NvDeviceInfoV0 {
    let mut info = NvDeviceInfoV0::new_zeroed();
    info.platform = 2;
    info.chipset = 0x194;
    info.revision = 0xa1;
    info.family = 9;
    info.ram_size = 16 << 30;
    info.ram_user = 15 << 30;
    info.chip[..4].copy_from_slice(b"AD04");
    info.name[..8].copy_from_slice(b"TEST GPU");
    info
}

/// The calls of a sweep on a device that serves every parameter with its number times 16, has no
/// zcull and gives [`info`] as its information.
fn sweep() -> Vec<Recorded> {
    let mut calls = Vec::new();
    NouveauHost.sweep(&mut |nr, args, _| {
        let (result, returned) = match nr {
            GETPARAM => {
                let mut param = DrmNouveauGetparam::read_from_bytes(args).unwrap();
                param.value = param.param * 16;
                (Ok(Vec::new()), param.as_bytes().to_vec())
            }
            NVIF if NvifIoctlV0::read_from_prefix(args).unwrap().0.type_ == NVIF_IOCTL_V0_MTHD => {
                let mut returned = args.to_vec();
                returned[DEVICE_INFO_AT..].copy_from_slice(info().as_bytes());
                (Ok(Vec::new()), returned)
            }
            NVIF => (Ok(Vec::new()), args.to_vec()),
            _ => (Err(Errno::EOPNOTSUPP), args.to_vec()),
        };
        let reply = match &result {
            Ok(segments) => Replied::Returned {
                args: returned.clone(),
                segments: segments.clone(),
            },
            Err(errno) => Replied::Failed {
                args: returned.clone(),
                errno: *errno,
            },
        };
        calls.push(Recorded {
            nr,
            args: args.to_vec(),
            segments: Vec::new(),
            reply,
        });
        Some(Called {
            result,
            args: returned,
        })
    });
    calls
}

#[test]
fn a_sweep_asks_for_each_lasting_parameter_the_zcull_layout_and_the_device_information() {
    let calls = sweep();
    let params: Vec<u64> = calls
        .iter()
        .take_while(|call| call.nr == GETPARAM)
        .map(|call| {
            DrmNouveauGetparam::read_from_bytes(&call.args)
                .unwrap()
                .param
        })
        .collect();
    let lasting: Vec<u64> = device_params().map(|param| param.id.into()).collect();
    assert_eq!(params, lasting);
    assert_eq!(lasting.len(), PARAMS.len() - 2);
    for reading in [NOUVEAU_GETPARAM_PTIMER_TIME, NOUVEAU_GETPARAM_VRAM_USED] {
        assert!(!params.contains(&reading.into()));
    }
    let rest = &calls[params.len()..];
    assert_eq!(rest[0].nr, GET_ZCULL_INFO);
    assert_eq!(rest[0].args, DrmNouveauGetZcullInfo::default().as_bytes());
    let device: Vec<&[u8]> = rest[1..]
        .iter()
        .map(|call| {
            assert_eq!(call.nr, NVIF);
            call.args.as_slice()
        })
        .collect();
    assert_eq!(device, device_info_calls().each_ref().map(Vec::as_slice));
}

#[test]
fn a_sweep_stops_when_the_session_closes() {
    let mut asked = 0;
    NouveauHost.sweep(&mut |_, _, _| {
        asked += 1;
        None
    });
    assert_eq!(asked, 1);
}

#[test]
fn the_report_names_each_parameter_the_device_information_and_the_errors_of_the_calls() {
    let report = NouveauHost.report_sweep(&sweep()).unwrap();
    let chipset = u64::from(NOUVEAU_GETPARAM_CHIPSET_ID) * 16;
    assert_eq!(
        report["params"]["NOUVEAU_GETPARAM_CHIPSET_ID"],
        json!({ "data": chipset })
    );
    assert_eq!(
        report["params"].as_object().map(serde_json::Map::len),
        Some(device_params().count())
    );
    assert_eq!(
        report["zcull_info"],
        json!({ "errno": Errno::EOPNOTSUPP.get() })
    );
    assert_eq!(
        report["device_info"],
        json!({ "data": {
            "platform": 2,
            "chipset": 0x194,
            "revision": 0xa1,
            "family": 9,
            "ram_size": 16u64 << 30,
            "ram_user": 15u64 << 30,
            "chip": "AD04",
            "name": "TEST GPU",
        } })
    );
    assert_eq!(
        NouveauHost.guest_rewritten(&report).unwrap(),
        BTreeSet::new()
    );
}

#[test]
fn the_report_keeps_a_lost_call_an_unknown_parameter_and_an_unreadable_call() {
    let param = |param: u64| DrmNouveauGetparam { param, value: 0 }.as_bytes().to_vec();
    let calls = [
        Recorded {
            nr: GETPARAM,
            args: param(NOUVEAU_GETPARAM_FB_SIZE.into()),
            segments: Vec::new(),
            reply: Replied::Lost,
        },
        Recorded {
            nr: GETPARAM,
            args: param(99),
            segments: Vec::new(),
            reply: Replied::Refused {
                errno: Errno::EINVAL,
            },
        },
        Recorded {
            nr: GETPARAM,
            args: Vec::from([1, 2]),
            segments: Vec::new(),
            reply: Replied::Lost,
        },
    ];
    let report = NouveauHost.report_sweep(&calls).unwrap();
    assert_eq!(
        report,
        json!({
            "params": {
                "NOUVEAU_GETPARAM_FB_SIZE": { "errno": Errno::ECANCELED.get() },
                "param 99": { "errno": Errno::EINVAL.get() },
            },
            "unreadable": [{ "nr": GETPARAM, "args": [1, 2] }],
        })
    );
}

#[test]
fn a_report_of_another_vendor_is_not_a_report_of_nouveau() {
    let foreign = json!({ "AMDGPU_INFO_MEMORY": { "data": {} } });
    assert!(NouveauHost.guest_rewritten(&foreign).is_err());
}
