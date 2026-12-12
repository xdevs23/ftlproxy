// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ftlproxy_amdgpu::nr::INFO;
use ftlproxy_host_driver::SessionCall;
use ftlproxy_host_driver::region::{RegionSizeError, region_size_for_vram};
use ftlproxy_uapi_amdgpu::{AMDGPU_INFO_MEMORY, DrmAmdgpuInfo, DrmAmdgpuMemoryInfo};
use ftlproxy_wire::segment::Segments;
use zerocopy::{FromBytes, IntoBytes};

const MEMORY_INFO_SIZE: u32 = 96;
const _: () = assert!(MEMORY_INFO_SIZE as usize == size_of::<DrmAmdgpuMemoryInfo>());

pub(crate) fn shared_region_size(
    call: &mut SessionCall<'_>,
) -> Result<Option<NonZeroU64>, RegionSizeError> {
    let args = DrmAmdgpuInfo {
        return_size: MEMORY_INFO_SIZE,
        query: AMDGPU_INFO_MEMORY,
        ..Default::default()
    };
    let called = call(INFO, args.as_bytes(), &[]).ok_or(RegionSizeError::NotRun)?;
    let mut returned = called.result.map_err(RegionSizeError::Failed)?;
    let data = Segments::new(&mut returned)
        .next()
        .and_then(Result::ok)
        .ok_or(RegionSizeError::Malformed)?;
    let info =
        DrmAmdgpuMemoryInfo::read_from_bytes(data).map_err(|_| RegionSizeError::Malformed)?;
    region_size_for_vram(info.vram.total_heap_size)
}
