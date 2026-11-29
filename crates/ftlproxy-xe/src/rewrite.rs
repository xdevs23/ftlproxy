// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Rewrites of query data, as pure functions of the data and of the facts the caller passes in.
//!
//! The data may lie at any alignment, so each rewrite reads the structs it changes as copies and
//! stores them back.

use ftlproxy_core::rewrite::{Bracket, ClockId, Malformed, SystemMemory};
use ftlproxy_uapi_xe::{
    DRM_XE_MEM_REGION_CLASS_SYSMEM, DrmXeMemRegion, DrmXeQueryEngineCycles, DrmXeQueryMemRegions,
};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::query::{ENGINE_CYCLES_CLOCKS, elements};

/// The fields of query data that a rewrite changes, by their names in the uAPI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changes {
    /// The fields that the rewrite changes in each item of the data that it changes.
    pub fields: &'static [&'static str],
    /// The items that the rewrite changes, for data that lists items: those whose field has the
    /// value. Without it, the rewrite changes the data as a whole.
    pub items: Option<Select>,
}

/// The items of a list whose field `field` has the value `value`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Select {
    /// The name of the field in the uAPI.
    pub field: &'static str,
    /// Its value.
    pub value: u64,
}

pub(crate) const MEM_REGIONS_CHANGES: Changes = Changes {
    fields: &["total_size", "used"],
    items: Some(Select {
        field: "mem_class",
        value: DRM_XE_MEM_REGION_CLASS_SYSMEM as u64,
    }),
};

pub(crate) fn mem_regions(data: &mut [u8], system: SystemMemory) -> Result<(), Malformed> {
    let regions =
        elements::<DrmXeQueryMemRegions, DrmXeMemRegion, _>(data, |header| header.num_mem_regions)?;
    let (regions, _) = data[regions].as_chunks_mut::<{ size_of::<DrmXeMemRegion>() }>();
    for region in regions {
        update(region, |region: &mut DrmXeMemRegion| {
            if u32::from(region.mem_class) == DRM_XE_MEM_REGION_CLASS_SYSMEM {
                region.total_size = system.total;
                region.used = system.used;
            }
        })?;
    }
    Ok(())
}

pub(crate) const ENGINE_CYCLES_CHANGES: Changes = Changes {
    fields: &["cpu_timestamp", "cpu_delta"],
    items: None,
};

pub(crate) fn engine_cycles(data: &mut [u8], clock: Bracket) -> Result<(), Malformed> {
    update(data, |cycles: &mut DrmXeQueryEngineCycles| {
        cycles.cpu_timestamp = clock.before.midpoint(clock.after);
        cycles.cpu_delta = cycles
            .cpu_delta
            .saturating_add(clock.before.abs_diff(clock.after) / 2);
    })
}

#[must_use]
pub(crate) fn engine_cycles_clock(data: &[u8]) -> Option<ClockId> {
    let cycles = DrmXeQueryEngineCycles::read_from_bytes(data).ok()?;
    ENGINE_CYCLES_CLOCKS
        .into_iter()
        .find(|clock| clock.id() == cycles.clockid)
}

/// # Errors
///
/// Fails when `bytes` has another length than a `T`.
pub fn update<T: FromBytes + IntoBytes + Immutable>(
    bytes: &mut [u8],
    change: impl FnOnce(&mut T),
) -> Result<(), Malformed> {
    let mut value = T::read_from_bytes(bytes).map_err(|_| Malformed)?;
    change(&mut value);
    bytes.copy_from_slice(value.as_bytes());
    Ok(())
}
