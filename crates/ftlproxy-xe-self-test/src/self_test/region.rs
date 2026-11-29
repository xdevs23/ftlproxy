// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;

use ftlproxy_core::rewrite::Malformed;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_XE_DEVICE_QUERY_MEM_REGIONS, DRM_XE_GEM_CREATE_FLAG_NEEDS_VISIBLE_VRAM,
    DRM_XE_MEM_REGION_CLASS_SYSMEM, DRM_XE_MEM_REGION_CLASS_VRAM, DrmXeMemRegion,
};
use ftlproxy_xe_host::query;

use super::SelfTest;
use super::failure::StepFailure;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Region {
    System,
    Vram,
}

impl Region {
    fn class(self) -> u16 {
        match self {
            Region::System => const { narrow(DRM_XE_MEM_REGION_CLASS_SYSMEM) },
            Region::Vram => const { narrow(DRM_XE_MEM_REGION_CLASS_VRAM) },
        }
    }

    pub(super) fn flags(self) -> u32 {
        match self {
            Region::System => 0,
            Region::Vram => DRM_XE_GEM_CREATE_FLAG_NEEDS_VISIBLE_VRAM,
        }
    }
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Region::System => "system memory",
            Region::Vram => "VRAM",
        })
    }
}

impl SelfTest<'_> {
    pub(super) fn region(&mut self, region: Region) -> Result<Option<DrmXeMemRegion>, StepFailure> {
        let data = self.query(DRM_XE_DEVICE_QUERY_MEM_REGIONS)?;
        let found = query::mem_regions(&data)
            .map_err(|Malformed| StepFailure::MemRegionsMalformed)?
            .find(|found| found.mem_class == region.class());
        Ok(found)
    }
}

pub(super) fn placement(region: &DrmXeMemRegion) -> Result<u32, StepFailure> {
    1u32.checked_shl(region.instance.into())
        .ok_or(StepFailure::PlacementBeyondMask {
            instance: region.instance,
        })
}
