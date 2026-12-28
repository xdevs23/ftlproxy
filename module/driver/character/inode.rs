// SPDX-License-Identifier: GPL-2.0-only

//! The inode of an open file of a character device, whose address space holds the mappings of that
//! file alone, so that its link takes them away without touching the mappings of other files.

use core::ptr::NonNull;

use kernel::error::from_err_ptr;
use kernel::prelude::*;

use crate::sys;

/// An inode of the pseudo filesystem of the module, which an open file of a character device has
/// as its address space, as a DRM device has an inode of the pseudo filesystem of DRM.
pub(super) struct FileInode(NonNull<sys::inode>);

// SAFETY: the inode belongs to the file alone, which only reads its address space, whose users the
// kernel synchronizes.
unsafe impl Send for FileInode {}

// SAFETY: as for `Send`.
unsafe impl Sync for FileInode {}

impl FileInode {
    pub(super) fn new() -> Result<FileInode> {
        // SAFETY: the shim returns a new inode or an error pointer.
        let inode = from_err_ptr(unsafe { sys::ftlproxy_inode_new() })?;
        NonNull::new(inode).map(FileInode).ok_or(ENOMEM)
    }

    /// The address space of the mappings of the file.
    pub(super) fn address_space(&self) -> *mut sys::address_space {
        // SAFETY: the inode lives until the drop, and its address space with it.
        unsafe { (*self.0.as_ptr()).i_mapping }
    }
}

impl Drop for FileInode {
    fn drop(&mut self) {
        // SAFETY: `new` got the inode from the shim, which takes it back once.
        unsafe { sys::ftlproxy_inode_free(self.0.as_ptr()) };
    }
}
