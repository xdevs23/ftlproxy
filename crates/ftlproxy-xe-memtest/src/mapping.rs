// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::io;
use std::mem::ManuallyDrop;
use std::os::fd::AsRawFd;
use std::ptr;

use crate::error::MemtestError;

pub(crate) struct Mapping {
    pub(crate) addr: *mut u8,
    pub(crate) len: usize,
}

impl Mapping {
    pub(crate) fn new(
        file: &File,
        offset: u64,
        len: usize,
        kind: libc::c_int,
    ) -> Result<Mapping, MemtestError> {
        let fake_offset =
            libc::off_t::try_from(offset).map_err(|_| MemtestError::OffsetBeyondMmap { offset })?;
        Mapping::map(file.as_raw_fd(), fake_offset, len, kind)
    }

    pub(crate) fn anonymous(len: usize) -> Result<Mapping, MemtestError> {
        Mapping::map(-1, 0, len, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS)
    }

    fn map(
        fd: libc::c_int,
        offset: libc::off_t,
        len: usize,
        flags: libc::c_int,
    ) -> Result<Mapping, MemtestError> {
        // SAFETY: a new mapping, at an address that the kernel chooses, overlaps no memory of the
        // program.
        let addr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                flags,
                fd,
                offset,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(MemtestError::Mmap(io::Error::last_os_error()));
        }
        Ok(Mapping {
            addr: addr.cast(),
            len,
        })
    }

    pub(crate) fn write(&self, offset: usize, bytes: &[u8]) {
        assert!(
            offset
                .checked_add(bytes.len())
                .is_some_and(|end| end <= self.len),
            "a write beyond the mapping"
        );
        // SAFETY: the assertion keeps `offset` within the mapping.
        let destination = unsafe { self.addr.add(offset) };
        // SAFETY: the bytes are within the mapping, which nothing else in the program refers to.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), destination, bytes.len()) };
    }

    pub(crate) fn read(&self, offset: usize, len: usize) -> Vec<u8> {
        assert!(
            offset.checked_add(len).is_some_and(|end| end <= self.len),
            "a read beyond the mapping"
        );
        let mut bytes = vec![0; len];
        // SAFETY: the assertion keeps `offset` within the mapping.
        let source = unsafe { self.addr.add(offset) };
        // SAFETY: the bytes are within the mapping, which nothing else in the program refers to.
        unsafe { ptr::copy_nonoverlapping(source, bytes.as_mut_ptr(), len) };
        bytes
    }

    pub(crate) fn unmap(self) -> Result<(), MemtestError> {
        ManuallyDrop::new(self).munmap()
    }

    fn munmap(&mut self) -> Result<(), MemtestError> {
        // SAFETY: both callers end the life of the mapping, so nothing refers to its memory after
        // this.
        if unsafe { libc::munmap(self.addr.cast(), self.len) } < 0 {
            return Err(MemtestError::Munmap(io::Error::last_os_error()));
        }
        Ok(())
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        let _unmapped_at_exit_at_the_latest = self.munmap();
    }
}
