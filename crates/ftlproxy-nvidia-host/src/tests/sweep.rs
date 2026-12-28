// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_host_driver::sweep::{Recorded, Replied, SweepReport};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nvidia::{
    DRM_IOCTL_NVIDIA_DMABUF_SUPPORTED, DRM_IOCTL_NVIDIA_FENCE_SUPPORTED,
    DRM_IOCTL_NVIDIA_GET_DEV_INFO, DrmNvidiaGetDevInfoParams,
};
use ftlproxy_wire::{Called, Errno};
use serde_json::json;
use zerocopy::IntoBytes;

use crate::NvidiaHost;
use crate::sweep;

fn recorded(nr: u32, args: Vec<u8>, reply: Replied) -> Recorded {
    Recorded {
        nr,
        args,
        segments: Vec::new(),
        reply,
    }
}

#[test]
fn the_sweep_queries_the_device_information_and_its_features() {
    let mut called = Vec::new();
    sweep::run(&mut |nr, args, _| {
        called.push((nr, args.len()));
        Some(Called {
            result: Ok(Vec::new()),
            args: args.to_vec(),
        })
    });
    assert_eq!(
        called,
        [
            (
                ioc_nr(DRM_IOCTL_NVIDIA_GET_DEV_INFO),
                size_of::<DrmNvidiaGetDevInfoParams>()
            ),
            (ioc_nr(DRM_IOCTL_NVIDIA_FENCE_SUPPORTED), 0),
            (ioc_nr(DRM_IOCTL_NVIDIA_DMABUF_SUPPORTED), 0),
        ]
    );
    let mut stopped = 0;
    sweep::run(&mut |_, _, _| {
        stopped += 1;
        None
    });
    assert_eq!(stopped, 1);
}

#[test]
fn the_report_holds_the_device_information_and_which_features_the_device_has() {
    let info = DrmNvidiaGetDevInfoParams {
        gpu_id: 0x100,
        supports_alloc: 1,
        ..Default::default()
    };
    let calls = [
        recorded(
            ioc_nr(DRM_IOCTL_NVIDIA_GET_DEV_INFO),
            DrmNvidiaGetDevInfoParams::default().as_bytes().to_vec(),
            Replied::Returned {
                args: info.as_bytes().to_vec(),
                segments: Vec::new(),
            },
        ),
        recorded(
            ioc_nr(DRM_IOCTL_NVIDIA_FENCE_SUPPORTED),
            Vec::new(),
            Replied::Returned {
                args: Vec::new(),
                segments: Vec::new(),
            },
        ),
        recorded(
            ioc_nr(DRM_IOCTL_NVIDIA_DMABUF_SUPPORTED),
            Vec::new(),
            Replied::Failed {
                args: Vec::new(),
                errno: Errno::EINVAL,
            },
        ),
    ];
    let report = NvidiaHost.report_sweep(&calls).unwrap();
    assert_eq!(
        report,
        json!({
            "device_info": { "data": {
                "gpu_id": 0x100,
                "mig_device": 0,
                "primary_index": 0,
                "supports_alloc": 1,
                "generic_page_kind": 0,
                "page_kind_generation": 0,
                "sector_layout": 0,
                "supports_sync_fd": 0,
                "supports_semsurf": 0,
            }},
            "fence_supported": { "data": true },
            "dmabuf_supported": { "errno": Errno::EINVAL.get() },
        })
    );
    let rewritten: Vec<String> = NvidiaHost
        .guest_rewritten(&report)
        .unwrap()
        .into_iter()
        .map(|pointer| pointer.to_string())
        .collect();
    assert_eq!(rewritten, ["/device_info/data/primary_index"]);
    let failed_info = json!({
        "device_info": { "errno": Errno::EINVAL.get() },
    });
    assert!(NvidiaHost.guest_rewritten(&failed_info).unwrap().is_empty());
    assert!(
        NvidiaHost
            .guest_rewritten(&json!({ "params": {} }))
            .is_err()
    );
}
