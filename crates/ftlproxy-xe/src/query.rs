// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! `DEVICE_QUERY`: the walk of its argument struct and the registry of its query ids.
//!
//! A call with `size` 0 requests the size of the query data and does not pass data. Any other
//! `size` must be that size, and `data` points to that many bytes. xe fails a call with another
//! size before it reads or writes any data, and so does the walk, for a query whose data has a
//! fixed size.

use core::ops::RangeFrom;

use ftlproxy_core::rewrite::{ClockId, Malformed};
use ftlproxy_core::walk::{Dir, Fit, Report, Visitor, Walk};
use ftlproxy_uapi_xe::{
    DRM_XE_DEVICE_QUERY_CONFIG, DRM_XE_DEVICE_QUERY_ENGINE_CYCLES, DRM_XE_DEVICE_QUERY_ENGINES,
    DRM_XE_DEVICE_QUERY_EU_STALL, DRM_XE_DEVICE_QUERY_GT_LIST, DRM_XE_DEVICE_QUERY_GT_TOPOLOGY,
    DRM_XE_DEVICE_QUERY_HWCONFIG, DRM_XE_DEVICE_QUERY_MEM_REGIONS, DRM_XE_DEVICE_QUERY_OA_UNITS,
    DRM_XE_DEVICE_QUERY_PXP_STATUS, DRM_XE_DEVICE_QUERY_UC_FW_VERSION, DrmXeDeviceQuery,
    DrmXeQueryEngineCycles, DrmXeQueryPxpStatus, DrmXeQueryUcFwVersion,
};
use zerocopy::{FromBytes, Immutable, KnownLayout};

use crate::Refusal;

/// A query id, with its name and the data that `data` points to.
#[derive(Debug)]
pub struct Query {
    /// The query id.
    pub id: u32,
    /// The name of the query id in the uAPI, without `DRM_XE_DEVICE_QUERY_`.
    pub name: &'static str,
    /// The data.
    pub data: Data,
}

/// xe fails every other clock id with `EINVAL`, by `__clock_id_to_func` in
/// `drivers/gpu/drm/xe/xe_query.c` of Linux 7.2.9, read 2026-10-20.
pub const ENGINE_CYCLES_CLOCKS: [ClockId; 5] = [
    ClockId::Realtime,
    ClockId::Monotonic,
    ClockId::MonotonicRaw,
    ClockId::Boottime,
    ClockId::Tai,
];

/// The data of a query.
#[derive(Clone, Copy, Debug)]
pub enum Data {
    /// A struct of `len` bytes that travels in direction `dir`.
    Fixed {
        /// The size of the struct.
        len: u32,
        /// Which way the struct travels.
        dir: Dir,
    },
    /// Bytes that xe writes, as many as it reports for a call with `size` 0. Their number
    /// depends on the device.
    Reported,
}

impl Data {
    /// Whether the caller's data is sent to xe.
    #[must_use]
    pub const fn sends(self) -> bool {
        matches!(self, Data::Fixed { dir, .. } if dir.sends())
    }
}

const fn len<T>() -> u32 {
    let [b0, b1, b2, b3, rest @ ..] = size_of::<T>().to_le_bytes();
    let fits = matches!(rest.as_slice(), [] | [0, 0, 0, 0]);
    assert!(fits, "a struct size beyond 32 bits");
    u32::from_le_bytes([b0, b1, b2, b3])
}

const fn reported(id: u32, name: &'static str) -> Query {
    Query {
        id,
        name,
        data: Data::Reported,
    }
}

/// Every query id of the uAPI.
pub const QUERIES: &[Query] = &[
    reported(DRM_XE_DEVICE_QUERY_ENGINES, "ENGINES"),
    reported(DRM_XE_DEVICE_QUERY_MEM_REGIONS, "MEM_REGIONS"),
    reported(DRM_XE_DEVICE_QUERY_CONFIG, "CONFIG"),
    reported(DRM_XE_DEVICE_QUERY_GT_LIST, "GT_LIST"),
    reported(DRM_XE_DEVICE_QUERY_HWCONFIG, "HWCONFIG"),
    reported(DRM_XE_DEVICE_QUERY_GT_TOPOLOGY, "GT_TOPOLOGY"),
    Query {
        id: DRM_XE_DEVICE_QUERY_ENGINE_CYCLES,
        name: "ENGINE_CYCLES",
        data: Data::Fixed {
            len: len::<DrmXeQueryEngineCycles>(),
            dir: Dir::InOut,
        },
    },
    Query {
        id: DRM_XE_DEVICE_QUERY_UC_FW_VERSION,
        name: "UC_FW_VERSION",
        data: Data::Fixed {
            len: len::<DrmXeQueryUcFwVersion>(),
            dir: Dir::InOut,
        },
    },
    reported(DRM_XE_DEVICE_QUERY_OA_UNITS, "OA_UNITS"),
    Query {
        id: DRM_XE_DEVICE_QUERY_PXP_STATUS,
        name: "PXP_STATUS",
        data: Data::Fixed {
            len: len::<DrmXeQueryPxpStatus>(),
            dir: Dir::Out,
        },
    },
    reported(DRM_XE_DEVICE_QUERY_EU_STALL, "EU_STALL"),
];

/// The query `id`, if the uAPI defines it.
#[must_use]
pub fn query(id: u32) -> Option<&'static Query> {
    QUERIES.iter().find(|query| query.id == id)
}

/// # Errors
///
/// Fails when the data has another length than its header and the elements that it counts.
pub fn listed<H: FromBytes + KnownLayout + Immutable, T: FromBytes, C>(
    data: &[u8],
    count: impl FnOnce(&H) -> C,
) -> Result<impl Iterator<Item = T> + '_, Malformed>
where
    usize: TryFrom<C>,
{
    let elements = &data[elements::<H, T, C>(data, count)?];
    Ok(elements
        .chunks_exact(size_of::<T>())
        .filter_map(|element| T::read_from_bytes(element).ok()))
}

pub(crate) fn elements<H: FromBytes + KnownLayout + Immutable, T, C>(
    data: &[u8],
    count: impl FnOnce(&H) -> C,
) -> Result<RangeFrom<usize>, Malformed>
where
    usize: TryFrom<C>,
{
    let (header, rest) = H::read_from_prefix(data).map_err(|_| Malformed)?;
    let len = usize::try_from(count(&header)).map_err(|_| Malformed)?;
    if Some(rest.len()) == len.checked_mul(size_of::<T>()) {
        Ok(size_of::<H>()..)
    } else {
        Err(Malformed)
    }
}

pub(crate) struct DeviceQuery;

impl Walk for DeviceQuery {
    type Struct = DrmXeDeviceQuery;

    fn selector(args: &DrmXeDeviceQuery) -> Option<u32> {
        Some(args.query)
    }

    fn walk<V: Visitor>(args: &mut DrmXeDeviceQuery, v: &mut V) -> Result<(), V::Error> {
        v.must_be_zero(&args.extensions)?;
        let Some(query) = query(args.query) else {
            return v.deny(&Refusal::UnknownQuery);
        };
        v.scalar(&mut args.query)?;
        match query.data {
            Data::Fixed { len, dir } => {
                if args.size != 0 && args.size != len {
                    return v.deny(&Refusal::QuerySize);
                }
                v.scalar(&mut args.size)?;
                v.blob(&mut args.data, args.size, dir)?;
            }
            Data::Reported => {
                v.reported_out(&mut args.data, &mut args.size, Report::bytes(Fit::Exact))?;
            }
        }
        v.reserved(&args.reserved)
    }
}
