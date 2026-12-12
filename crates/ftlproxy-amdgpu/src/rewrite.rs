// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Rewrites of `AMDGPU_INFO` query data as pure functions of the data and of guest facts.
//!
//! `AMDGPU_INFO` copies only up to the caller's `return_size` bytes, so each rewrite handles any
//! prefix length up to the full struct size and only updates fields completely contained in the
//! buffer.

use core::mem::offset_of;

use ftlproxy_core::rewrite::{Malformed, SystemMemory};
use ftlproxy_uapi_amdgpu::{DrmAmdgpuHeapInfo, DrmAmdgpuInfoVramGtt, DrmAmdgpuMemoryInfo};
use zerocopy::{FromBytes, IntoBytes};

/// The fields of `AMDGPU_INFO` data that a guest rewrite changes, as relative JSON pointer paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changes {
    /// Each entry is the sequence of object keys under the query's decoded `data` object.
    pub paths: &'static [&'static [&'static str]],
}

pub(crate) const MEMORY_CHANGES: Changes = Changes {
    paths: &[
        &["gtt", "total_heap_size"],
        &["gtt", "usable_heap_size"],
        &["gtt", "heap_usage"],
        &["gtt", "max_allocation"],
    ],
};

pub(crate) const VRAM_GTT_CHANGES: Changes = Changes {
    paths: &[&["gtt_size"]],
};

pub(crate) fn memory_info(data: &mut [u8], system: SystemMemory) -> Result<(), Malformed> {
    if data.len() > size_of::<DrmAmdgpuMemoryInfo>() {
        return Err(Malformed);
    }
    let gtt = offset_of!(DrmAmdgpuMemoryInfo, gtt);
    let total = clamp_u64_at(
        data,
        gtt + offset_of!(DrmAmdgpuHeapInfo, total_heap_size),
        system.total,
    )
    .unwrap_or(system.total);
    let usable = clamp_u64_at(
        data,
        gtt + offset_of!(DrmAmdgpuHeapInfo, usable_heap_size),
        total,
    )
    .unwrap_or(total);
    clamp_field(data, gtt + offset_of!(DrmAmdgpuHeapInfo, heap_usage), total);
    clamp_field(
        data,
        gtt + offset_of!(DrmAmdgpuHeapInfo, max_allocation),
        usable,
    );
    Ok(())
}

pub(crate) fn vram_gtt(data: &mut [u8], system: SystemMemory) -> Result<(), Malformed> {
    if data.len() > size_of::<DrmAmdgpuInfoVramGtt>() {
        return Err(Malformed);
    }
    clamp_field(
        data,
        offset_of!(DrmAmdgpuInfoVramGtt, gtt_size),
        system.total,
    );
    Ok(())
}

fn clamp_u64_at(data: &mut [u8], offset: usize, limit: u64) -> Option<u64> {
    let end = offset.checked_add(size_of::<u64>())?;
    let slot = data.get_mut(offset..end)?;
    let value = u64::read_from_bytes(slot).ok()?;
    let clamped = value.min(limit);
    slot.copy_from_slice(clamped.as_bytes());
    Some(clamped)
}

fn clamp_field(data: &mut [u8], offset: usize, limit: u64) {
    if let Some(end) = offset.checked_add(size_of::<u64>())
        && let Some(slot) = data.get_mut(offset..end)
        && let Ok(value) = u64::read_from_bytes(slot)
    {
        slot.copy_from_slice(value.min(limit).as_bytes());
    }
}
