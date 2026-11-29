// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate alloc;

use alloc::vec::Vec;

use ftlproxy_uapi_xe::DrmXeMemRegion;
use zerocopy::{Immutable, IntoBytes};

pub use crate::nr::{
    EXEC, EXEC_QUEUE_CREATE, EXEC_QUEUE_DESTROY, GEM_CREATE, VM_BIND, VM_CREATE, VM_DESTROY,
    WAIT_USER_FENCE,
};

/// # Panics
///
/// Panics for a class beyond 16 bits.
#[must_use]
pub fn region(mem_class: u32, instance: u16, total_size: u64, used: u64) -> DrmXeMemRegion {
    DrmXeMemRegion {
        mem_class: u16::try_from(mem_class).unwrap(),
        instance,
        min_page_size: 4096,
        total_size,
        used,
        cpu_visible_size: total_size,
        ..Default::default()
    }
}

#[must_use]
pub fn mem_regions_data(regions: &[DrmXeMemRegion]) -> Vec<u8> {
    counted_data(regions)
}

/// # Panics
///
/// Panics for more items than 32 bits count.
#[must_use]
pub fn counted_data<T: IntoBytes + Immutable>(items: &[T]) -> Vec<u8> {
    let count = u32::try_from(items.len()).unwrap();
    let mut data = [count, 0].as_bytes().to_vec();
    data.extend_from_slice(items.as_bytes());
    data
}
