// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use ftlproxy_core::walk::{DeviceFact, Registry};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nvidia::{
    DRM_IOCTL_NVIDIA_FENCE_SUPPORTED, DRM_IOCTL_NVIDIA_GET_DEV_INFO,
    DRM_IOCTL_NVIDIA_GET_DRM_FILE_UNIQUE_ID, DrmNvidiaGetDevInfoParams,
    DrmNvidiaGetDrmFileUniqueIdParams,
};
use zerocopy::IntoBytes;

use super::{Recorder, Seen, walk_ioctl, walked};
use crate::Nvidia;
use crate::render::GetDevInfo;

#[test]
fn the_device_information_names_the_card_of_the_device_of_the_caller() {
    let mut seen = [Seen::Scalar; 9].to_vec();
    seen[2] = Seen::DeviceFact(DeviceFact::PrimaryIndex);
    assert_eq!(
        walked::<GetDevInfo>(DrmNvidiaGetDevInfoParams::default()),
        seen
    );
    let mut args = DrmNvidiaGetDevInfoParams::default().as_bytes().to_vec();
    let walk = walk_ioctl(&Nvidia, ioc_nr(DRM_IOCTL_NVIDIA_GET_DEV_INFO), &mut args);
    assert_eq!(walk, (seen, Ok(())));
}

#[test]
fn a_feature_query_takes_no_argument() {
    let (seen, walked) = walk_ioctl(&Nvidia, ioc_nr(DRM_IOCTL_NVIDIA_FENCE_SUPPORTED), &mut []);
    assert_eq!((seen, walked), ([].into(), Ok(())));
}

#[test]
fn drm_file_unique_id_walks_without_mutating_session() {
    let mut args = std::vec![0; size_of::<DrmNvidiaGetDrmFileUniqueIdParams>()];
    let mut recorder = Recorder::default();
    let ioctl = Nvidia
        .ioctl::<Recorder>(ioc_nr(DRM_IOCTL_NVIDIA_GET_DRM_FILE_UNIQUE_ID))
        .expect("a registered render ioctl");
    assert_eq!(ioctl.walk(&mut args, &mut recorder), Ok(()));
    assert_eq!(recorder.seen, [Seen::Scalar]);
    assert!(!recorder.mutates);
}
