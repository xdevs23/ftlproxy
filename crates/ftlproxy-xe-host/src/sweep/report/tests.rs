// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_uapi_xe::{
    DRM_XE_MEM_REGION_CLASS_SYSMEM, DrmXeEngine, DrmXeGt, XE_QUERY_UC_TYPE_HUC,
};
use ftlproxy_wire::{Errno, segment};
use zerocopy::IntoBytes;

use super::*;

fn list(bytes: Option<&[u8]>) -> Vec<u8> {
    let mut list = Vec::new();
    if let Some(bytes) = bytes {
        segment::push(&mut list, u32::try_from(bytes.len()).unwrap())
            .unwrap()
            .copy_from_slice(bytes);
    }
    list
}

fn call(
    query: u32,
    size: u32,
    sent: Option<&[u8]>,
    reply: Result<(u32, Option<&[u8]>), Errno>,
) -> Recorded {
    let args = DrmXeDeviceQuery {
        query,
        size,
        ..Default::default()
    };
    Recorded {
        nr: DEVICE_QUERY,
        args: args.as_bytes().to_vec(),
        segments: list(sent),
        reply: match reply {
            Ok((size, data)) => Replied::Returned {
                args: DrmXeDeviceQuery { size, ..args }.as_bytes().to_vec(),
                segments: list(data),
            },
            Err(errno) => Replied::Failed {
                args: args.as_bytes().to_vec(),
                errno,
            },
        },
    }
}

#[test]
fn replies_are_decoded_under_the_names_of_their_queries() {
    let mut engines = [1u32, 0].as_bytes().to_vec();
    engines.extend_from_slice(DrmXeEngine::default().as_bytes());
    let huc = DrmXeQueryUcFwVersion {
        uc_type: u16::try_from(XE_QUERY_UC_TYPE_HUC).unwrap(),
        ..Default::default()
    };
    let enodev = Errno::new(19).unwrap();
    let calls = [
        call(DRM_XE_DEVICE_QUERY_ENGINES, 0, None, Ok((40, None))),
        call(
            DRM_XE_DEVICE_QUERY_ENGINES,
            40,
            None,
            Ok((40, Some(&engines))),
        ),
        call(DRM_XE_DEVICE_QUERY_HWCONFIG, 0, None, Ok((3, None))),
        call(
            DRM_XE_DEVICE_QUERY_HWCONFIG,
            3,
            None,
            Ok((3, Some(&[1, 2, 3]))),
        ),
        call(
            DRM_XE_DEVICE_QUERY_UC_FW_VERSION,
            32,
            Some(huc.as_bytes()),
            Err(enodev),
        ),
        call(
            DRM_XE_DEVICE_QUERY_UC_FW_VERSION,
            32,
            Some(DrmXeQueryUcFwVersion::default().as_bytes()),
            Ok((32, None)),
        ),
        call(DRM_XE_DEVICE_QUERY_EU_STALL, 0, None, Err(enodev)),
    ];
    let sha256 = "039058c6f2c0cb492c533b0a4d14ef77cc0f78abccced5287d84a1a2011cfb81";
    assert_eq!(
        report(&calls).unwrap(),
        json!({
            "ENGINES": {
                "size": 40,
                "data": [{ "engine_class": 0, "engine_instance": 0, "gt_id": 0 }],
            },
            "HWCONFIG": { "size": 3, "data": { "length": 3, "sha256": sha256 } },
            "UC_FW_VERSION": { "calls": [
                { "input": { "uc_type": 1 }, "errno": 19 },
                { "input": { "uc_type": 0 }, "no_data": null },
            ] },
            "EU_STALL": { "errno": 19 },
        })
    );
}

#[test]
fn a_gt_list_with_bytes_after_the_gts_that_it_counts_appears_as_hex() {
    let mut gts = [1u32, 0].as_bytes().to_vec();
    gts.extend_from_slice(DrmXeGt::default().as_bytes());
    gts.push(7);
    let size = u32::try_from(gts.len()).unwrap();
    let calls = [call(
        DRM_XE_DEVICE_QUERY_GT_LIST,
        size,
        None,
        Ok((size, Some(&gts))),
    )];
    assert_eq!(
        report(&calls).unwrap(),
        json!({ "GT_LIST": { "data": { "hex": hex(&gts) } } })
    );
}

#[test]
fn guest_rewrites_name_the_system_memory_and_the_clock_readings() {
    let sysmem = DRM_XE_MEM_REGION_CLASS_SYSMEM;
    let report = json!({
        "MEM_REGIONS": { "size": 2, "data": [
            { "mem_class": 1, "total_size": 9 },
            { "mem_class": sysmem, "total_size": 8 },
        ] },
        "ENGINE_CYCLES": { "size": 40, "calls": [{ "input": {}, "data": {} }, { "input": {}, "errno": 22 }] },
        "ENGINES": { "size": 8, "data": [] },
    });
    let pointers: Vec<String> = guest_rewritten(&report)
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        pointers,
        [
            "/ENGINE_CYCLES/calls/0/data/cpu_delta",
            "/ENGINE_CYCLES/calls/0/data/cpu_timestamp",
            "/MEM_REGIONS/data/1/total_size",
            "/MEM_REGIONS/data/1/used",
        ]
    );
}

#[test]
fn a_call_whose_argument_struct_does_not_parse_is_reported_as_unreadable() {
    let enodev = Errno::new(19).unwrap();
    let calls = [
        Recorded {
            nr: DEVICE_QUERY,
            args: vec![1, 2],
            segments: Vec::new(),
            reply: Replied::Refused { errno: enodev },
        },
        Recorded {
            nr: DEVICE_QUERY,
            args: vec![3],
            segments: Vec::new(),
            reply: Replied::Returned {
                args: vec![3],
                segments: Vec::new(),
            },
        },
    ];
    assert_eq!(
        report(&calls).unwrap(),
        json!({ "unreadable": [{ "args": "0102", "errno": 19 }, { "args": "03" }] })
    );
}

#[test]
fn a_document_that_is_not_a_report_of_xe_has_no_rewritten_fields() {
    assert!(guest_rewritten(&json!({ "MEM_REGIONS": { "calls": 1 } })).is_err());
}
