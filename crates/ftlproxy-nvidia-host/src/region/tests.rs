// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nvidia::escape::CARD_INFO;
use ftlproxy_uapi_nvidia::rm::NvIoctlCardInfo;
use ftlproxy_uapi_nvidia::{DRM_IOCTL_NVIDIA_GET_DEV_INFO, DrmNvidiaGetDevInfoParams};
use ftlproxy_wire::{Called, Errno, SessionFile};
use zerocopy::{FromBytes, IntoBytes};

use super::shared_region_size;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

fn card(gpu_id: u32, reg_size: u64, fb_size: u64) -> NvIoctlCardInfo {
    NvIoctlCardInfo {
        valid: 1,
        gpu_id,
        reg_size,
        fb_size,
        ..NvIoctlCardInfo::default()
    }
}

type Size = Result<Option<NonZeroU64>, RegionSizeError>;

/// The file, the number and the argument length of each call.
type Asked = Vec<(SessionFile, u32, usize)>;

/// The size for a host whose render node is the GPU `gpu`, among the GPUs `cards`, and the calls
/// that the size asked of the host.
fn host(gpu: Result<u32, Errno>, cards: &[NvIoctlCardInfo]) -> (Size, Asked) {
    let mut asked = Vec::new();
    let size = shared_region_size(&mut |file, nr, args, segments| {
        assert!(segments.is_empty(), "the queries send no data");
        asked.push((file, nr, args.len()));
        let returned = match (file, gpu) {
            (SessionFile::Render, Ok(gpu_id)) => DrmNvidiaGetDevInfoParams {
                gpu_id,
                ..DrmNvidiaGetDevInfoParams::read_from_bytes(args).unwrap()
            }
            .as_bytes()
            .to_vec(),
            (SessionFile::Render, Err(errno)) => return Some(failed(errno, args)),
            (SessionFile::Character(_), _) => {
                let mut room = <[NvIoctlCardInfo]>::ref_from_bytes(args).unwrap().to_vec();
                if room.len() < cards.len() {
                    return Some(failed(Errno::EINVAL, args));
                }
                room[..cards.len()].copy_from_slice(cards);
                room.as_bytes().to_vec()
            }
        };
        Some(Called {
            result: Ok(Vec::new()),
            args: returned,
        })
    });
    (size, asked)
}

fn failed(errno: Errno, args: &[u8]) -> Called<Vec<u8>> {
    Called {
        result: Err(errno),
        args: args.to_vec(),
    }
}

#[test]
fn the_region_holds_twice_the_registers_and_aperture_of_the_gpu_of_the_render_node() {
    let cards = [
        card(0x100, 16 * MIB, 256 * MIB),
        card(0x300, 16 * MIB, 32 * GIB),
    ];
    let (size, asked) = host(Ok(0x300), &cards);
    assert_eq!(size, Ok(NonZeroU64::new(128 * GIB)));
    let card = size_of::<NvIoctlCardInfo>();
    let control = SessionFile::Character(0);
    let dev_info = size_of::<DrmNvidiaGetDevInfoParams>();
    assert_eq!(
        asked,
        [
            (
                SessionFile::Render,
                ioc_nr(DRM_IOCTL_NVIDIA_GET_DEV_INFO),
                dev_info
            ),
            (control, ioc_nr(CARD_INFO), card),
            (control, ioc_nr(CARD_INFO), 2 * card),
        ]
    );
}

#[test]
fn a_gpu_that_the_control_file_does_not_list_has_no_region_size() {
    let (size, _) = host(Ok(0x300), &[card(0x100, 16 * MIB, 256 * MIB)]);
    assert_eq!(size, Err(RegionSizeError::Unlisted));
}

#[test]
fn a_failed_device_query_fails_the_size_with_its_error() {
    let (size, asked) = host(Err(Errno::EACCES), &[]);
    assert_eq!(size, Err(RegionSizeError::Failed(Errno::EACCES)));
    assert_eq!(asked.len(), 1);
}

#[test]
fn a_query_that_does_not_run_stops_the_size() {
    let size = shared_region_size(&mut |_, _, _, _| None);
    assert_eq!(size, Err(RegionSizeError::NotRun));
}
