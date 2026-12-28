// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ftlproxy_host_driver::SessionCall;
use ftlproxy_host_driver::region::{RegionSizeError, region_size_for_vram};
use ftlproxy_nouveau::nr::GETPARAM;
use ftlproxy_uapi_nouveau::{DrmNouveauGetparam, NOUVEAU_GETPARAM_FB_SIZE};
use zerocopy::{FromBytes, IntoBytes};

/// The shared region for the VRAM that `GETPARAM` reports as `FB_SIZE`.
pub(crate) fn shared_region_size(
    call: &mut SessionCall<'_>,
) -> Result<Option<NonZeroU64>, RegionSizeError> {
    let args = DrmNouveauGetparam {
        param: NOUVEAU_GETPARAM_FB_SIZE.into(),
        value: 0,
    };
    let called = call(GETPARAM, args.as_bytes(), &[]).ok_or(RegionSizeError::NotRun)?;
    if let Err(errno) = called.result {
        return Err(RegionSizeError::Failed(errno));
    }
    let returned = DrmNouveauGetparam::read_from_bytes(&called.args)
        .map_err(|_| RegionSizeError::Malformed)?;
    region_size_for_vram(returned.value)
}
