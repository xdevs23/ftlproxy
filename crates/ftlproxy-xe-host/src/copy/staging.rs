// SPDX-License-Identifier: GPL-3.0-only

use std::ptr::{self, NonNull};

use ftlproxy_host_driver::bind::MemoryMap;
use ftlproxy_host_driver::wire_errno;
use rustix::mm::{MapFlags, ProtFlags};

use super::{CopyError, STAGING_VA};
use crate::bind::BindOp;

pub(super) struct Staging {
    start: NonNull<u8>,
    pub(super) len: usize,
}

// SAFETY: the memory belongs to the value alone, and any thread may use it.
unsafe impl Send for Staging {}

impl Staging {
    pub(super) fn new(len: usize) -> Result<Staging, CopyError> {
        let protection = ProtFlags::READ | ProtFlags::WRITE;
        // SAFETY: `mmap` is the only way to memory that a userptr bind takes in whole pages, and
        // a new private mapping at an address that the kernel picks overlaps no memory in use.
        let start = unsafe {
            rustix::mm::mmap_anonymous(ptr::null_mut(), len, protection, MapFlags::PRIVATE)
        }
        .map_err(|error| CopyError::MapStaging(wire_errno(error)))?;
        Ok(Staging {
            start: NonNull::new(start.cast()).ok_or(CopyError::OutOfMemory)?,
            len,
        })
    }

    /// # Safety
    ///
    /// The memory must go after every VM that the operation maps it into.
    pub(super) unsafe fn map(&self, pat_index: u16) -> BindOp {
        let read_only = false;
        let executable = false;
        // SAFETY: the memory is readable and writable for as long as the value lives, and the
        // caller vouches that it lives as long as the VM.
        let map = unsafe {
            MemoryMap::new(
                self.start.as_ptr().addr(),
                STAGING_VA,
                self.len as u64,
                read_only,
                executable,
            )
        };
        BindOp::map_memory(&map, pat_index)
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: a slice over the mapping is the only way to its bytes. The mapping is
        // readable, has `len` bytes, and lives as long as the value, which the borrow of the
        // slice cannot outlive.
        unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.len) }
    }

    pub(super) fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as for `bytes`, the mapping is writable, and while the mutable borrow of the
        // value lasts, no other slice of it exists.
        unsafe { std::slice::from_raw_parts_mut(self.start.as_ptr(), self.len) }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        // SAFETY: the mapping is this one, and no slice of it outlives the value.
        let unmapped = unsafe { rustix::mm::munmap(self.start.as_ptr().cast(), self.len) };
        unmapped.expect("a whole mapping of this process unmaps");
    }
}
