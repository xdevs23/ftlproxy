// SPDX-License-Identifier: GPL-2.0-only

//! A reference to the open file of a file descriptor of the calling process.

use core::ptr::NonNull;

use kernel::prelude::*;

use crate::sys;

/// A reference to an open file, which it drops as it goes.
pub(crate) struct FileRef(NonNull<sys::file>);

impl FileRef {
    /// The file that the caller holds as `fd`.
    ///
    /// # Errors
    ///
    /// Fails with `EBADF` for a descriptor of no open file.
    pub(crate) fn get(fd: c_uint) -> Result<Self> {
        // SAFETY: `fget` validates `fd` and returns null or a referenced `struct file`.
        let file = unsafe { sys::fget(fd) };
        NonNull::new(file).map(Self).ok_or(EBADF)
    }

    pub(crate) fn as_ptr(&self) -> *mut sys::file {
        self.0.as_ptr()
    }
}

impl Drop for FileRef {
    fn drop(&mut self) {
        // SAFETY: `FileRef` owns the reference acquired by `fget`.
        unsafe { sys::fput(self.0.as_ptr()) };
    }
}
