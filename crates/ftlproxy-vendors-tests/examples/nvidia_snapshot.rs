// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::{env, io};

use ftlproxy_core::character::{CharacterDevices, CharacterNode, Minor};
use ftlproxy_exec_snapshot::{Origin, Snapshot, SnapshotDrm, SnapshotIdentity};
use ftlproxy_host_driver::sweep::{Recorded, Replied};
use ftlproxy_nvidia::{CONTROL, GPU, Nvidia};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nvidia::escape::{CARD_INFO, CHECK_VERSION_STR, STATUS_CODE};
use ftlproxy_uapi_nvidia::rm::{
    NV_VERSION_STRING, NvIoctlCardInfo, NvIoctlRmApiVersion, NvIoctlStatusCode, NvPciInfoT,
};
use ftlproxy_uapi_nvidia::{DRM_IOCTL_NVIDIA_GET_DEV_INFO, DrmNvidiaGetDevInfoParams};
use zerocopy::{FromZeros, IntoBytes};

use pci_header::{PciIds, vga_controller};

mod pci_header;

const NVIDIA: u16 = 0x10de;
const SYNTHETIC_GPU_DEVICE: u16 = 0x0001;
const KIB: u64 = 1024;

const BUS: u8 = 1;
/// The id of the GPU at `BUS`:00.0, as nvidia-open numbers a GPU by its PCI address.
const GPU_ID: u32 = (BUS as u32) << 8;
const GPU_MINOR: u32 = 3;

/// `NV_RM_API_VERSION_REPLY_RECOGNIZED` in `kernel-open/common/inc/nv-ioctl.h` of nvidia-open.
const VERSION_RECOGNIZED: u32 = 1;

fn main() -> io::Result<()> {
    let path = env::args_os().nth(1).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "usage: nvidia_snapshot <file>")
    })?;
    nvidia().write(path.as_ref())
}

fn nvidia() -> Snapshot {
    Snapshot {
        format: Snapshot::FORMAT,
        origin: Origin::Synthetic {
            description: format!(
                "the configuration header of a synthetic nvidia-drm GPU and the DRM version of \
                 nvidia-drm, whose render node answers DRM_IOCTL_NVIDIA_GET_DEV_INFO with the GPU \
                 {GPU_ID:#x}, whose control file nvidiactl answers NV_ESC_CHECK_VERSION_STR of \
                 nvidia-open 595.112.07 and lists the GPU as the only card, at the minor \
                 {GPU_MINOR} with 32 KiB of registers and 32 KiB of framebuffer, and whose GPU \
                 file nvidia{GPU_MINOR} answers NV_ESC_STATUS_CODE of the GPU, as the only \
                 recorded calls"
            ),
        },
        identity: SnapshotIdentity {
            pci_config: vga_controller(&PciIds {
                vendor: NVIDIA,
                device: SYNTHETIC_GPU_DEVICE,
                subsystem_vendor: NVIDIA,
                subsystem: 0,
            }),
            drm: SnapshotDrm {
                major: 0,
                minor: 0,
                patch: 0,
                name: "nvidia-drm".into(),
                date: "0".into(),
                desc: "nvidia-drm test driver".into(),
            },
            character_minors: Nvidia::CHARACTER_DEVICES
                .iter()
                .map(|device| match device.node.minor {
                    Minor::Fixed(minor) => minor,
                    Minor::OfHostFile => GPU_MINOR,
                })
                .collect(),
        },
        calls: vec![device_info()],
        character_calls: BTreeMap::from([
            (index_of(CONTROL), vec![card_info(), version()]),
            (index_of(GPU), vec![status_code()]),
        ]),
    }
}

fn index_of(node: CharacterNode) -> u8 {
    let index = Nvidia::CHARACTER_DEVICES
        .iter()
        .position(|device| device.node == node)
        .unwrap();
    u8::try_from(index).unwrap()
}

fn returned(nr: u32, args: &[u8], after: &[u8]) -> Recorded {
    Recorded {
        nr: ioc_nr(nr),
        args: args.to_vec(),
        segments: Vec::new(),
        reply: Replied::Returned {
            args: after.to_vec(),
            segments: Vec::new(),
        },
    }
}

fn device_info() -> Recorded {
    let info = DrmNvidiaGetDevInfoParams {
        gpu_id: GPU_ID,
        ..Default::default()
    };
    let asked = DrmNvidiaGetDevInfoParams::default();
    returned(
        DRM_IOCTL_NVIDIA_GET_DEV_INFO,
        asked.as_bytes(),
        info.as_bytes(),
    )
}

fn card_info() -> Recorded {
    let card = NvIoctlCardInfo {
        valid: 1,
        pci_info: NvPciInfoT {
            bus: BUS,
            vendor_id: NVIDIA,
            device_id: SYNTHETIC_GPU_DEVICE,
            ..Default::default()
        },
        gpu_id: GPU_ID,
        reg_size: 32 * KIB,
        fb_size: 32 * KIB,
        minor_number: GPU_MINOR,
        ..Default::default()
    };
    let asked = NvIoctlCardInfo::default();
    returned(CARD_INFO, asked.as_bytes(), card.as_bytes())
}

fn version() -> Recorded {
    let mut asked = NvIoctlRmApiVersion::new_zeroed();
    asked.version_string.as_mut_bytes()[..NV_VERSION_STRING.len()]
        .copy_from_slice(NV_VERSION_STRING);
    let answered = NvIoctlRmApiVersion {
        reply: VERSION_RECOGNIZED,
        ..asked
    };
    returned(CHECK_VERSION_STR, asked.as_bytes(), answered.as_bytes())
}

fn status_code() -> Recorded {
    let asked = NvIoctlStatusCode {
        bus: BUS,
        ..Default::default()
    };
    returned(STATUS_CODE, asked.as_bytes(), asked.as_bytes())
}
