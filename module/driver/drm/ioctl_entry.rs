// SPDX-License-Identifier: GPL-2.0-only

//! `drm_ioctl` cannot run a caller-sized ioctl: it does not pass the length of the argument bytes to
//! the driver function, and it copies the bytes back to the caller even when the call fails
//! (`drm_ioctl` in `drivers/gpu/drm/drm_ioctl.c` of Linux 7.3.5, checked on 2026-12-17).

use ftlproxy_uapi::drm::{DRM_COMMAND_BASE, DRM_IOCTL_BASE};
use ftlproxy_uapi::{drm, ioc_nr, ioc_returns, ioc_size, ioc_type};
use kernel::alloc::KVVec;
use kernel::error::{from_result, to_result};
use kernel::prelude::*;
use kernel::uaccess::{UserPtr, UserSlice};

use super::{device_of, run_ioctl, Files, Head, IOCTL_FLAGS};
use crate::sys;

type RunCopied =
    unsafe extern "C" fn(*mut sys::drm_device, *mut c_void, *mut sys::drm_file) -> c_int;

pub(super) struct CallerSized {
    by_index: KVec<bool>,
    run: RunCopied,
}

impl CallerSized {
    pub(super) fn new<F: Files>(by_index: KVec<bool>) -> CallerSized {
        CallerSized {
            by_index,
            run: run_copied_ioctl::<F>,
        }
    }

    fn find(&self, cmd: u32) -> Option<CallerSizedIoctl> {
        if ioc_type(cmd) != u32::from(DRM_IOCTL_BASE) {
            return None;
        }
        let nr = ioc_nr(cmd);
        let index = usize::try_from(nr.checked_sub(DRM_COMMAND_BASE)?).ok()?;
        if index >= self.by_index.len() {
            return None;
        }
        // SAFETY: safe code cannot call C, and `array_index_nospec` does not have preconditions.
        let index = unsafe { sys::ftlproxy_array_index_nospec(index, self.by_index.len()) };
        let caller_sized = *self.by_index.get(index)?;
        caller_sized.then_some(CallerSizedIoctl { nr, run: self.run })
    }
}

struct CallerSizedIoctl {
    nr: u32,
    run: RunCopied,
}

struct CopiedIoctl<'a> {
    nr: u32,
    args: &'a mut [u8],
}

type IoctlEntry = unsafe extern "C" fn(*mut sys::file, c_uint, c_ulong) -> c_long;

const _: [IoctlEntry; 2] = [sys::ftlproxy_unlocked_ioctl, ftlproxy_unlocked_ioctl];

#[cfg(CONFIG_COMPAT)]
const _: [IoctlEntry; 2] = [sys::ftlproxy_compat_ioctl, ftlproxy_compat_ioctl];

/// # Safety
///
/// `file` is an open file of a device that `alloc` allocated, during an ioctl call with the
/// command `cmd` and the argument `arg`.
#[no_mangle]
unsafe extern "C" fn ftlproxy_unlocked_ioctl(
    file: *mut sys::file,
    cmd: c_uint,
    arg: c_ulong,
) -> c_long {
    // SAFETY: the kernel passes the file as a raw pointer, and the caller guarantees that it is an
    // open file of a device that `alloc` allocated.
    match unsafe { find_caller_sized(file, cmd) } {
        Some(ioctl) => from_result(|| {
            let user = UserPtr::from_addr(arg);
            // SAFETY: the kernel passes the file as a raw pointer. The caller guarantees that it is
            // an open file of a device that `alloc` allocated, during an ioctl call, and
            // `find_caller_sized` returned `ioctl` for it.
            unsafe { run_caller_sized(file, ioctl, user, cmd) }?;
            Ok(0)
        }),
        // SAFETY: safe code cannot call C, and the caller guarantees that `file` is an open DRM
        // file.
        None => unsafe { sys::drm_ioctl(file, cmd, arg) },
    }
}

/// # Safety
///
/// `file` is an open file of a device that `alloc` allocated, during an ioctl call from a 32-bit
/// caller with the command `cmd` and the argument `arg`.
#[cfg(CONFIG_COMPAT)]
#[no_mangle]
unsafe extern "C" fn ftlproxy_compat_ioctl(
    file: *mut sys::file,
    cmd: c_uint,
    arg: c_ulong,
) -> c_long {
    // SAFETY: the kernel passes the file as a raw pointer, and the caller guarantees that it is an
    // open file of a device that `alloc` allocated.
    let Some(ioctl) = (unsafe { find_caller_sized(file, cmd) }) else {
        // SAFETY: safe code cannot call C, and the caller guarantees that `file` is an open DRM
        // file.
        return unsafe { sys::drm_compat_ioctl(file, cmd, arg) };
    };
    from_result(|| {
        let compat = u32::try_from(arg).map_err(|_| EFAULT)?;
        // SAFETY: safe code cannot call C, and `compat_ptr` does not have preconditions.
        let user = UserPtr::from_ptr(unsafe { sys::ftlproxy_compat_ptr(compat) });
        // SAFETY: the kernel passes the file as a raw pointer. The caller guarantees that it is an
        // open file of a device that `alloc` allocated, during an ioctl call, and
        // `find_caller_sized` returned `ioctl` for it.
        unsafe { run_caller_sized(file, ioctl, user, cmd) }?;
        Ok(0)
    })
}

/// # Safety
///
/// `file` is an open file of a device that `alloc` allocated.
unsafe fn find_caller_sized(file: *mut sys::file, cmd: u32) -> Option<CallerSizedIoctl> {
    // SAFETY: safe code cannot read through a raw pointer from the kernel. The caller guarantees
    // that `file` is an open file of a device that `alloc` allocated, and `drm_open` stored the DRM
    // file in `(*file).private_data` (`drm_open_helper` in `drivers/gpu/drm/drm_file.c` of Linux
    // 7.3.5, checked on 2026-12-17).
    let drm = unsafe { device_of((*file).private_data.cast()) };
    // SAFETY: the device is a raw pointer, and the caller guarantees that `alloc` allocated it.
    let head = unsafe { Head::of(drm) };
    head.caller_sized.find(cmd)
}

/// # Safety
///
/// `file` is an open file of a device that `alloc` allocated, during an ioctl call, and `ioctl` is
/// what `find_caller_sized` returns for `file`.
unsafe fn run_caller_sized(
    file: *mut sys::file,
    ioctl: CallerSizedIoctl,
    user: UserPtr,
    cmd: u32,
) -> Result {
    let len = ioc_size(cmd);
    let takes = (cmd >> drm::_IOC_DIRSHIFT) & drm::_IOC_DIRMASK & drm::_IOC_WRITE != 0;
    let (reader, mut writer) = UserSlice::new(user, len).reader_writer();
    let mut args = KVVec::new();
    if takes {
        reader.read_all(&mut args, GFP_KERNEL)?;
    } else {
        args.resize(len, 0, GFP_KERNEL)?;
    }
    let mut copied = CopiedIoctl {
        nr: ioctl.nr,
        args: &mut args,
    };
    // SAFETY: safe code cannot call C. The caller guarantees that `file` is an open file of a
    // device that `alloc` allocated, so `CallerSized::new` made `ioctl.run` for the files of the
    // device. `drm_ioctl_kernel` passes `copied` only to `ioctl.run`, together with the DRM file and
    // the device that it reads from `file`, and `copied` lives until `drm_ioctl_kernel` returns
    // (`drm_ioctl_kernel` in `drivers/gpu/drm/drm_ioctl.c` of Linux 7.3.5, checked on 2026-12-17).
    let ran = unsafe {
        sys::drm_ioctl_kernel(file, Some(ioctl.run), (&raw mut copied).cast(), IOCTL_FLAGS)
    };
    to_result(c_int::try_from(ran)?)?;
    if ioc_returns(cmd) {
        writer.write_slice(&args)?;
    }
    Ok(())
}

/// # Safety
///
/// `data` points to a [`CopiedIoctl`] that only this function uses while it runs, and `file` is an
/// open file of `drm`, which `alloc` allocated with files `F`, during an ioctl call.
unsafe extern "C" fn run_copied_ioctl<F: Files>(
    drm: *mut sys::drm_device,
    data: *mut c_void,
    file: *mut sys::drm_file,
) -> c_int {
    // SAFETY: the DRM core passes the data as an untyped pointer, and the caller guarantees that
    // it points to a `CopiedIoctl` that only this function uses.
    let copied = unsafe { &mut *data.cast::<CopiedIoctl<'_>>() };
    // SAFETY: the device and the file are raw pointers, and the caller guarantees that `file` is an
    // open file of `drm`, which `alloc` allocated with files `F`, during an ioctl call.
    unsafe { run_ioctl::<F>(drm, file, copied.nr, copied.args) }
}
