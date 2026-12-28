// SPDX-License-Identifier: GPL-2.0-only

//! The page faults of mappings whose frames the driver inserts as the program touches them.

use kernel::page::PAGE_SHIFT;

use crate::sys;

pub(crate) const OOM: sys::vm_fault_t = sys::vm_fault_reason_VM_FAULT_OOM as sys::vm_fault_t;

pub(crate) const SIGBUS: sys::vm_fault_t = sys::vm_fault_reason_VM_FAULT_SIGBUS as sys::vm_fault_t;

const INSERTED: sys::vm_fault_t = sys::vm_fault_reason_VM_FAULT_NOPAGE as sys::vm_fault_t;

/// # Safety
///
/// `insert_one` fits the mapping, and the `count` pages from `address` on lie in it, each with the
/// frame that the mapping maps there. The pages after the first go in until one fails, which then
/// faults again on its own.
pub(crate) unsafe fn insert(
    insert_one: unsafe extern "C" fn(*mut sys::vm_area_struct, usize, usize) -> sys::vm_fault_t,
    vma: *mut sys::vm_area_struct,
    address: usize,
    pfn: usize,
    count: usize,
) -> sys::vm_fault_t {
    // SAFETY: the caller vouches for the first page.
    let hit = unsafe { insert_one(vma, address, pfn) };
    for next in 1..count {
        // SAFETY: the caller vouches for the pages.
        let inserted = unsafe { insert_one(vma, address + (next << PAGE_SHIFT), pfn + next) };
        if inserted != INSERTED {
            break;
        }
    }
    hit
}
