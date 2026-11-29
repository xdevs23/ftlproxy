// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ftlproxy_core::rewrite::Malformed;
use ftlproxy_host_driver::unknown_device::UnknownDevice;
use ftlproxy_host_driver::{DeviceFile, call};
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_DEVICE_QUERY, DRM_XE_MEM_REGION_CLASS_VRAM, DRM_XE_QUERY_GT_TYPE_MAIN,
    DrmXeDeviceQuery, DrmXeEngine, DrmXeEngineClassInstance, DrmXeGt, DrmXeMemRegion,
    DrmXeQueryEngines, DrmXeQueryGtList, DrmXeQueryMemRegions,
};
use ftlproxy_wire::Errno;
use ftlproxy_xe::query::listed;

use crate::quirk::{self, GraphicsVersion, Platform};

/// # Errors
///
/// Fails with the error number of the query.
pub fn device_query(file: &dyn DeviceFile, query: u32) -> Result<Vec<u8>, Errno> {
    let mut ask = DrmXeDeviceQuery {
        query,
        ..Default::default()
    };
    // SAFETY: the ioctl is the only way to the query data of xe. The struct is the one of the
    // command, it has no extension, and with the size 0 the kernel follows no pointer and writes
    // only the size (`xe_query_ioctl` in `xe_query.c` of Linux 7.2.9).
    unsafe { call(file, DRM_IOCTL_XE_DEVICE_QUERY, &mut ask) }?;
    let len = usize::try_from(ask.size).map_err(|_| Errno::ENOMEM)?;
    let mut data = Vec::new();
    data.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
    data.resize(len, 0);
    ask.data = data.as_mut_ptr().addr() as u64;
    // SAFETY: as above, and the data points to a writable buffer of exactly the size beside it,
    // which lives until the ioctl returns.
    unsafe { call(file, DRM_IOCTL_XE_DEVICE_QUERY, &mut ask) }?;
    Ok(data)
}

/// # Errors
///
/// Fails as [`main_platform`] fails.
pub fn coherent_pat(data: &[u8]) -> Result<u16, UnknownDevice> {
    main_platform(data).map(|(_, platform)| platform.coherent_pat)
}

pub(crate) fn main_platform(data: &[u8]) -> Result<(DrmXeGt, &'static Platform), UnknownDevice> {
    let main = main_gt(data)
        .map_err(|Malformed| UnknownDevice::ReplyMalformed)?
        .ok_or(UnknownDevice::GenerationUnreported)?;
    let version = GraphicsVersion::of_gt(&main);
    let platform =
        quirk::platform(version).ok_or(UnknownDevice::GenerationUnlisted(version.major))?;
    Ok((main, platform))
}

fn main_gt(data: &[u8]) -> Result<Option<DrmXeGt>, Malformed> {
    Ok(gt_list(data)?.find(|gt| u32::from(gt.type_) == DRM_XE_QUERY_GT_TYPE_MAIN))
}

/// # Errors
///
/// Fails when the data has another length than its header and the engines that it counts.
pub fn engines(
    data: &[u8],
) -> Result<impl Iterator<Item = DrmXeEngineClassInstance> + '_, Malformed> {
    let listed = listed(data, |header: &DrmXeQueryEngines| header.num_engines)?;
    Ok(listed.map(|engine: DrmXeEngine| engine.instance))
}

/// # Errors
///
/// Fails when the data has another length than its header and the GTs that it counts.
pub fn gt_list(data: &[u8]) -> Result<impl Iterator<Item = DrmXeGt> + '_, Malformed> {
    listed(data, |header: &DrmXeQueryGtList| header.num_gt)
}

/// # Errors
///
/// Fails when the data has another length than its header and the regions that it counts.
pub fn mem_regions(data: &[u8]) -> Result<impl Iterator<Item = DrmXeMemRegion> + '_, Malformed> {
    listed(data, |header: &DrmXeQueryMemRegions| header.num_mem_regions)
}

pub(crate) fn region_size(data: &[u8]) -> Result<Option<NonZeroU64>, Malformed> {
    let vram = DRM_XE_MEM_REGION_CLASS_VRAM;
    let mut regions = mem_regions(data)?.filter(|region| u32::from(region.mem_class) == vram);
    let total = regions.try_fold(0u64, |sum, region| sum.checked_add(region.total_size));
    match total.ok_or(Malformed)? {
        0 => Ok(None),
        total => total
            .checked_next_power_of_two()
            .and_then(|size| size.checked_mul(2))
            .map(NonZeroU64::new)
            .ok_or(Malformed),
    }
}

#[cfg(test)]
mod tests;
