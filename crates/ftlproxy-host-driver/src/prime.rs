// SPDX-License-Identifier: GPL-3.0-only

//! The PRIME ioctls of the DRM core, which turn a buffer object of a DRM file into a dma-buf and a
//! dma-buf into a buffer object of a DRM file.

use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

use ftlproxy_uapi::drm::{
    DRM_IOCTL_PRIME_FD_TO_HANDLE, DRM_IOCTL_PRIME_HANDLE_TO_FD, DrmPrimeHandle,
};
use ftlproxy_wire::Errno;
use rustix::fs::OFlags;

use crate::call;

/// `DRM_CLOEXEC | DRM_RDWR`: drm.h of Linux 7.3.5 defines them as `O_CLOEXEC` and `O_RDWR`, which
/// the generated layouts lack, checked 2026-11-30.
const EXPORT_FLAGS: OFlags = OFlags::CLOEXEC.union(OFlags::RDWR);

/// Exports the buffer object `handle` of the DRM file `device` as a dma-buf that the CPU may map
/// for reading and writing.
///
/// # Errors
///
/// Fails with the error number of the driver, such as for an object that it does not export.
pub fn handle_to_fd(device: BorrowedFd<'_>, handle: u32) -> Result<OwnedFd, Errno> {
    let mut prime = DrmPrimeHandle {
        handle,
        flags: EXPORT_FLAGS.bits(),
        fd: -1,
    };
    // SAFETY: an ioctl takes its argument struct as a raw pointer, so it has no safe form. The
    // struct holds a handle, flags and a file descriptor, none of which the kernel follows into
    // memory of the process.
    unsafe { call(&device, DRM_IOCTL_PRIME_HANDLE_TO_FD, &mut prime) }?;
    // SAFETY: a successful DRM_IOCTL_PRIME_HANDLE_TO_FD installs a new file descriptor for the
    // dma-buf that belongs to the caller alone, so the owned descriptor closes nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(prime.fd) })
}

/// Imports the dma-buf `buffer` into the DRM file `device`, as the handle of a buffer object of the
/// file. A file that has a handle for the dma-buf already gets that handle, without a second
/// reference to the object.
///
/// # Errors
///
/// Fails with the error number of the driver, such as for a file that is no dma-buf.
pub fn fd_to_handle(device: BorrowedFd<'_>, buffer: BorrowedFd<'_>) -> Result<u32, Errno> {
    let mut prime = DrmPrimeHandle {
        handle: 0,
        flags: 0,
        fd: buffer.as_raw_fd(),
    };
    // SAFETY: as in `handle_to_fd`. The descriptor stays open while the ioctl runs, since `buffer`
    // borrows it.
    unsafe { call(&device, DRM_IOCTL_PRIME_FD_TO_HANDLE, &mut prime) }?;
    Ok(prime.handle)
}
