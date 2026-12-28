// SPDX-License-Identifier: GPL-3.0-only

//! The size of the shared memory region for a GPU of nvidia-open. The device file of the GPU maps
//! its registers and the aperture of its framebuffer (`nvidia_mmap_helper` in
//! `kernel-open/nvidia/nv-mmap.c`), whose sizes `NV_ESC_CARD_INFO` on the control file reports for
//! the GPU that `DRM_IOCTL_NVIDIA_GET_DEV_INFO` names.

use std::num::NonZeroU64;

use ftlproxy_core::character::CharacterDevices;
use ftlproxy_host_driver::FileCall;
use ftlproxy_host_driver::region::{RegionSizeError, region_size_for_vram};
use ftlproxy_nvidia::{CONTROL, Nvidia};
use ftlproxy_uapi::{ioc_nr, ioc_resized};
use ftlproxy_uapi_nvidia::escape::CARD_INFO;
use ftlproxy_uapi_nvidia::rm::NvIoctlCardInfo;
use ftlproxy_uapi_nvidia::{DRM_IOCTL_NVIDIA_GET_DEV_INFO, DrmNvidiaGetDevInfoParams};
use ftlproxy_wire::{Errno, SessionFile};
use zerocopy::{FromBytes, IntoBytes};

/// The region for the registers and the framebuffer aperture of the GPU, as
/// [`region_size_for_vram`] sizes it for memory of the device.
pub(crate) fn shared_region_size(
    query: &mut FileCall<'_>,
) -> Result<Option<NonZeroU64>, RegionSizeError> {
    let gpu = gpu_id(query)?;
    let card = card_of(query, gpu)?;
    let mapped = (card.reg_size.checked_add(card.fb_size)).ok_or(RegionSizeError::Malformed)?;
    region_size_for_vram(mapped)
}

fn gpu_id(query: &mut FileCall<'_>) -> Result<u32, RegionSizeError> {
    let asked = DrmNvidiaGetDevInfoParams::default();
    let nr = ioc_nr(DRM_IOCTL_NVIDIA_GET_DEV_INFO);
    let called = query(SessionFile::Render, nr, asked.as_bytes(), &[]);
    let called = called.ok_or(RegionSizeError::NotRun)?;
    if let Err(errno) = called.result {
        return Err(RegionSizeError::Failed(errno));
    }
    let info = DrmNvidiaGetDevInfoParams::read_from_bytes(&called.args)
        .map_err(|_| RegionSizeError::Malformed)?;
    Ok(info.gpu_id)
}

/// The card of the GPU `gpu` among the cards that the control file lists, which it lists only
/// into room for all of them, so the room doubles until they fit (`nvidia_read_card_info` in
/// `kernel-open/nvidia/nv.c`).
fn card_of(query: &mut FileCall<'_>, gpu: u32) -> Result<NvIoctlCardInfo, RegionSizeError> {
    let control = control_file()?;
    let mut room = 1;
    loop {
        let cards = vec![NvIoctlCardInfo::default(); room];
        let called = query(control, ioc_nr(CARD_INFO), cards.as_bytes(), &[]);
        let called = called.ok_or(RegionSizeError::NotRun)?;
        match called.result {
            Ok(_) => {
                let listed = <[NvIoctlCardInfo]>::ref_from_bytes(&called.args)
                    .map_err(|_| RegionSizeError::Malformed)?;
                return (listed.iter())
                    .find(|card| card.valid != 0 && card.gpu_id == gpu)
                    .copied()
                    .ok_or(RegionSizeError::Unlisted);
            }
            Err(Errno::EINVAL) if fits(room * 2) => room *= 2,
            Err(errno) => return Err(RegionSizeError::Failed(errno)),
        }
    }
}

fn fits(cards: usize) -> bool {
    ioc_resized(CARD_INFO, cards * size_of::<NvIoctlCardInfo>()).is_some()
}

fn control_file() -> Result<SessionFile, RegionSizeError> {
    let index = (Nvidia::CHARACTER_DEVICES.iter())
        .position(|device| device.node == CONTROL)
        .and_then(|index| u8::try_from(index).ok())
        .ok_or(RegionSizeError::NoQuery(Errno::ENODEV))?;
    Ok(SessionFile::Character(index))
}

#[cfg(test)]
mod tests;
