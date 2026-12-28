// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::ptr;

use ftlproxy_host_driver::wire_errno;
use ftlproxy_wire::Errno;
use rustix::mm::{MapFlags, MprotectFlags, ProtFlags};

/// Whether the host kernel lets a shared mapping of the first `len` bytes of `file` write. The
/// driver of a device file may grant a mapping less than the file was opened for, and only takes
/// the right to write away when it maps, by clearing `VM_MAYWRITE`, so a read-only mapping that
/// then asks to write finds out.
///
/// # Errors
///
/// Fails with the error of the host kernel when it refuses the mapping.
pub(crate) fn writable(file: &File, len: u64) -> Result<bool, Errno> {
    let len = usize::try_from(len).map_err(|_| Errno::ENOMEM)?;
    // SAFETY: a new mapping at an address that the kernel picks overlaps no memory in use.
    let start = unsafe {
        rustix::mm::mmap(
            ptr::null_mut(),
            len,
            ProtFlags::READ,
            MapFlags::SHARED,
            file,
            0,
        )
    }
    .map_err(wire_errno)?;
    let write = MprotectFlags::READ | MprotectFlags::WRITE;
    // SAFETY: the mapping is the one above, which nothing reads or writes.
    let upgraded = unsafe { rustix::mm::mprotect(start, len, write) };
    // SAFETY: as above; nothing refers to the mapping once it is gone.
    unsafe { rustix::mm::munmap(start, len) }.map_err(wire_errno)?;
    match upgraded {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::ACCESS) => Ok(false),
        Err(error) => Err(wire_errno(error)),
    }
}

#[cfg(test)]
mod tests;
