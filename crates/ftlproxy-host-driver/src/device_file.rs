// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::os::fd::BorrowedFd;
use std::ptr;

use ftlproxy_uapi::drm::{DRM_IOCTL_VERSION, DrmVersion as DrmVersionArgument};
use ftlproxy_wire::{DrmVersion, Errno};
use rustix::ioctl::{Ioctl, IoctlOutput, Opcode};

use crate::{DeviceFile, wire_errno};

/// # Safety
///
/// As [`DeviceFile::ioctl`] requires.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub unsafe fn ioctl(fd: BorrowedFd<'_>, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
    struct Raw {
        cmd: u32,
        arg: *mut c_void,
    }

    // SAFETY: the caller vouches for the argument.
    unsafe impl Ioctl for Raw {
        type Output = ();
        const IS_MUTATING: bool = true;

        fn opcode(&self) -> Opcode {
            self.cmd as Opcode
        }

        fn as_ptr(&mut self) -> *mut c_void {
            self.arg
        }

        unsafe fn output_from_ptr(_: IoctlOutput, _: *mut c_void) -> rustix::io::Result<()> {
            Ok(())
        }
    }

    // SAFETY: the caller vouches for the argument.
    unsafe { rustix::ioctl::ioctl(fd, Raw { cmd, arg }) }.map_err(wire_errno)
}

impl DeviceFile for BorrowedFd<'_> {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: the caller vouches for the argument.
        unsafe { ioctl(*self, cmd, arg) }
    }
}

/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn drm_version(fd: BorrowedFd<'_>) -> Result<DrmVersion<Vec<u8>>, Errno> {
    let mut version = DrmVersionArgument {
        version_major: 0,
        version_minor: 0,
        version_patchlevel: 0,
        name_len: 0,
        name: ptr::null_mut(),
        date_len: 0,
        date: ptr::null_mut(),
        desc_len: 0,
        desc: ptr::null_mut(),
    };
    // SAFETY: the ioctl is the only way to the name of the DRM driver of a file. With the lengths
    // 0 the kernel writes only the lengths and the numbers.
    unsafe { ioctl(fd, DRM_IOCTL_VERSION, (&raw mut version).cast()) }?;
    let buffer = |len: u64| {
        usize::try_from(len)
            .map(|len| vec![0; len])
            .map_err(|_| Errno::ENOMEM)
    };
    let mut name = buffer(version.name_len)?;
    let mut date = buffer(version.date_len)?;
    let mut desc = buffer(version.desc_len)?;
    version.name = name.as_mut_ptr().cast();
    version.date = date.as_mut_ptr().cast();
    version.desc = desc.as_mut_ptr().cast();
    // SAFETY: as above, and each string pointer points to a buffer of the length beside it.
    unsafe { ioctl(fd, DRM_IOCTL_VERSION, (&raw mut version).cast()) }?;
    Ok(DrmVersion {
        major: version.version_major,
        minor: version.version_minor,
        patch: version.version_patchlevel,
        name,
        date,
        desc,
    })
}
