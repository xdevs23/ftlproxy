// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ftlproxy_host_driver::SessionCall;
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_uapi_xe::{DRM_XE_DEVICE_QUERY_MEM_REGIONS, DrmXeDeviceQuery};
use ftlproxy_wire::Called;
use ftlproxy_wire::segment::Segments;
use ftlproxy_xe::nr::DEVICE_QUERY;
use zerocopy::{FromBytes, IntoBytes};

use crate::query::region_size;

pub(crate) fn shared_region_size(
    call: &mut SessionCall<'_>,
) -> Result<Option<NonZeroU64>, RegionSizeError> {
    let mut query = |size| {
        let args = DrmXeDeviceQuery {
            query: DRM_XE_DEVICE_QUERY_MEM_REGIONS,
            size,
            ..Default::default()
        };
        call(DEVICE_QUERY, args.as_bytes(), &[]).ok_or(RegionSizeError::NotRun)
    };
    let Called { result, args } = query(0)?;
    let _no_data = result.map_err(RegionSizeError::NoQuery)?;
    let size = DrmXeDeviceQuery::read_from_bytes(&args)
        .map_err(|_| RegionSizeError::Malformed)?
        .size;
    let mut returned = query(size)?.result.map_err(RegionSizeError::Failed)?;
    let data = Segments::new(&mut returned)
        .next()
        .and_then(Result::ok)
        .ok_or(RegionSizeError::Malformed)?;
    region_size(data).map_err(|_| RegionSizeError::Malformed)
}

#[cfg(test)]
mod tests;
