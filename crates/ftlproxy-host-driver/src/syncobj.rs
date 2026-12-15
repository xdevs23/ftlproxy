// SPDX-License-Identifier: GPL-3.0-only

//! The syncobj ioctls of the DRM core: creating, destroying, exporting, importing, transferring,
//! signalling, querying, and watching binary and timeline syncobjs.

use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::ptr;

use ftlproxy_uapi::drm::{
    DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_DESTROY, DRM_IOCTL_SYNCOBJ_EVENTFD,
    DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE, DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD, DRM_IOCTL_SYNCOBJ_QUERY,
    DRM_IOCTL_SYNCOBJ_SIGNAL, DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL, DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT,
    DRM_IOCTL_SYNCOBJ_TRANSFER, DRM_SYNCOBJ_CREATE_SIGNALED, DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL,
    DrmSyncobjArray, DrmSyncobjCreate, DrmSyncobjDestroy, DrmSyncobjEventfd, DrmSyncobjHandle,
    DrmSyncobjTimelineArray, DrmSyncobjTimelineWait, DrmSyncobjTransfer, SYNCOBJ_WAIT_NO_DEADLINE,
};
use ftlproxy_wire::Errno;

use crate::{DeviceFile, call};

/// Creates a DRM syncobj on `file`, optionally initially signalled.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn create(file: &dyn DeviceFile, signaled: bool) -> Result<u32, Errno> {
    let mut args = DrmSyncobjCreate {
        handle: 0,
        flags: if signaled {
            DRM_SYNCOBJ_CREATE_SIGNALED
        } else {
            0
        },
    };
    // SAFETY: an ioctl takes its argument struct as a raw pointer, so it has no safe form.
    // `DrmSyncobjCreate` holds only a handle and flags; the kernel follows no pointers in it.
    unsafe { call(file, DRM_IOCTL_SYNCOBJ_CREATE, &mut args) }?;
    Ok(args.handle)
}

/// Destroys the DRM syncobj `handle` on `file`.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn destroy(file: &dyn DeviceFile, handle: u32) -> Result<(), Errno> {
    let mut args = DrmSyncobjDestroy { handle, pad: 0 };
    // SAFETY: as in `create`; `DrmSyncobjDestroy` holds only a handle and padding.
    unsafe { call(file, DRM_IOCTL_SYNCOBJ_DESTROY, &mut args) }
}

/// Exports the DRM syncobj `handle` on `file` as an opaque syncobj file descriptor (`flags = 0`).
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn handle_to_fd(file: &dyn DeviceFile, handle: u32) -> Result<OwnedFd, Errno> {
    let mut args = DrmSyncobjHandle {
        handle,
        flags: 0,
        fd: -1,
        pad: 0,
        point: 0,
    };
    // SAFETY: as in `create`; `DrmSyncobjHandle` holds only scalar fields and an output fd.
    unsafe { call(file, DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD, &mut args) }?;
    // SAFETY: a successful `DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD` installs a new file descriptor owned
    // exclusively by the caller, so wrapping it in `OwnedFd` closes nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(args.fd) })
}

/// Imports a DRM syncobj file descriptor `fd` into `file` (`flags = 0`).
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn fd_to_handle(file: &dyn DeviceFile, fd: BorrowedFd<'_>) -> Result<u32, Errno> {
    let mut args = DrmSyncobjHandle {
        handle: 0,
        flags: 0,
        fd: fd.as_raw_fd(),
        pad: 0,
        point: 0,
    };
    // SAFETY: as in `handle_to_fd`. `fd` remains open while the ioctl runs because `BorrowedFd`
    // borrows it for the duration of the call.
    unsafe { call(file, DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE, &mut args) }?;
    Ok(args.handle)
}

/// Transfers a fence from `(src_handle, src_point)` to `(dst_handle, dst_point)` on `file`.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn transfer_point(
    file: &dyn DeviceFile,
    src_handle: u32,
    src_point: u64,
    dst_handle: u32,
    dst_point: u64,
) -> Result<(), Errno> {
    let mut args = DrmSyncobjTransfer {
        src_handle,
        dst_handle,
        src_point,
        dst_point,
        flags: 0,
        pad: 0,
    };
    // SAFETY: as in `create`; `DrmSyncobjTransfer` holds only scalar handles, points, and flags.
    unsafe { call(file, DRM_IOCTL_SYNCOBJ_TRANSFER, &mut args) }
}

/// Signals a binary DRM syncobj `handle` on `file`.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn signal_binary(file: &dyn DeviceFile, handle: u32) -> Result<(), Errno> {
    let mut args = DrmSyncobjArray {
        handles: ptr::from_ref(&handle).expose_provenance() as u64,
        count_handles: 1,
        pad: 0,
    };
    // SAFETY: `args.handles` points to the live stack-allocated `handle` (`count_handles = 1`) for
    // the entire duration of the ioctl.
    unsafe { call(file, DRM_IOCTL_SYNCOBJ_SIGNAL, &mut args) }
}

/// Signals timeline `point` on DRM syncobj `handle` on `file`.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn signal_timeline(file: &dyn DeviceFile, handle: u32, point: u64) -> Result<(), Errno> {
    let mut args = DrmSyncobjTimelineArray {
        handles: ptr::from_ref(&handle).expose_provenance() as u64,
        points: ptr::from_ref(&point).expose_provenance() as u64,
        count_handles: 1,
        flags: 0,
    };
    // SAFETY: `args.handles` and `args.points` point to the live stack-allocated `handle` and
    // `point` (`count_handles = 1`) for the entire duration of the ioctl.
    unsafe { call(file, DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL, &mut args) }
}

/// Queries the last signalled timeline point of DRM syncobj `handle` on `file`, retrying on
/// `EINTR`.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn query_timeline(file: &dyn DeviceFile, handle: u32) -> Result<u64, Errno> {
    let mut point = 0u64;
    let mut args = DrmSyncobjTimelineArray {
        handles: ptr::from_ref(&handle).expose_provenance() as u64,
        points: ptr::from_mut(&mut point).expose_provenance() as u64,
        count_handles: 1,
        flags: 0,
    };
    loop {
        // SAFETY: `args.handles` points to the live `handle` and `args.points` points to the live
        // writable `point` (`count_handles = 1`) for the entire duration of the ioctl.
        match unsafe { call(file, DRM_IOCTL_SYNCOBJ_QUERY, &mut args) } {
            Ok(()) => return Ok(point),
            Err(errno) if errno == Errno::EINTR => {}
            Err(errno) => return Err(errno),
        }
    }
}

/// Waits for timeline `point` on DRM syncobj `handle` on `file`, retrying on `EINTR`.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn wait_timeline(file: &dyn DeviceFile, handle: u32, point: u64) -> Result<(), Errno> {
    let mut args = DrmSyncobjTimelineWait {
        handles: ptr::from_ref(&handle).expose_provenance() as u64,
        points: ptr::from_ref(&point).expose_provenance() as u64,
        timeout_nsec: SYNCOBJ_WAIT_NO_DEADLINE,
        count_handles: 1,
        flags: DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL,
        ..Default::default()
    };
    loop {
        // SAFETY: `args.handles` points to the live `handle` and `args.points` points to the live
        // `point` (`count_handles = 1`) for the entire duration of the ioctl.
        match unsafe { call(file, DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT, &mut args) } {
            Ok(()) => return Ok(()),
            Err(errno) if errno == Errno::EINTR => {}
            Err(errno) => return Err(errno),
        }
    }
}

/// Registers `eventfd` to be signalled when timeline `point` of DRM syncobj `handle` signals.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub fn register_eventfd(
    file: &dyn DeviceFile,
    handle: u32,
    point: u64,
    eventfd: BorrowedFd<'_>,
) -> Result<(), Errno> {
    let mut args = DrmSyncobjEventfd {
        handle,
        flags: 0,
        point,
        fd: eventfd.as_raw_fd(),
        pad: 0,
    };
    // SAFETY: `DrmSyncobjEventfd` holds only scalar fields and `eventfd` stays open while the
    // ioctl runs because `BorrowedFd` borrows it.
    unsafe { call(file, DRM_IOCTL_SYNCOBJ_EVENTFD, &mut args) }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::os::fd::{AsFd, AsRawFd, IntoRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;

    use ftlproxy_uapi::drm::{
        DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_DESTROY, DRM_IOCTL_SYNCOBJ_EVENTFD,
        DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE, DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD, DRM_IOCTL_SYNCOBJ_QUERY,
        DRM_IOCTL_SYNCOBJ_SIGNAL, DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL,
        DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT, DRM_IOCTL_SYNCOBJ_TRANSFER, DRM_SYNCOBJ_CREATE_SIGNALED,
        DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL, DrmSyncobjArray, DrmSyncobjCreate, DrmSyncobjDestroy,
        DrmSyncobjEventfd, DrmSyncobjHandle, DrmSyncobjTimelineArray, DrmSyncobjTimelineWait,
        DrmSyncobjTransfer, SYNCOBJ_WAIT_NO_DEADLINE,
    };
    use ftlproxy_wire::Errno;

    use super::{
        create, destroy, fd_to_handle, handle_to_fd, query_timeline, register_eventfd,
        signal_binary, signal_timeline, transfer_point, wait_timeline,
    };
    use crate::DeviceFile;

    struct FakeDevice {
        seen_cmds: RefCell<Vec<u32>>,
        query_eintr_once: RefCell<bool>,
        wait_eintr_once: RefCell<bool>,
        wait_error: RefCell<Option<Errno>>,
        export_fd: RefCell<Option<OwnedFd>>,
    }

    impl FakeDevice {
        fn new() -> FakeDevice {
            FakeDevice {
                seen_cmds: RefCell::new(Vec::new()),
                query_eintr_once: RefCell::new(true),
                wait_eintr_once: RefCell::new(true),
                wait_error: RefCell::new(None),
                export_fd: RefCell::new(None),
            }
        }
        unsafe fn timeline_wait_ioctl(&self, arg: *mut c_void) -> Result<(), Errno> {
            let mut eintr = self.wait_eintr_once.borrow_mut();
            if *eintr {
                *eintr = false;
                return Err(Errno::EINTR);
            }
            if let Some(errno) = *self.wait_error.borrow() {
                return Err(errno);
            }
            // SAFETY: test double receives `&mut DrmSyncobjTimelineWait` from `call`.
            let args = unsafe { &*arg.cast::<DrmSyncobjTimelineWait>() };
            assert_eq!(args.count_handles, 1);
            assert_eq!(args.flags, DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL);
            assert_eq!(args.timeout_nsec, SYNCOBJ_WAIT_NO_DEADLINE);
            let handle_ptr =
                std::ptr::with_exposed_provenance::<u32>(usize::try_from(args.handles).unwrap());
            let point_ptr =
                std::ptr::with_exposed_provenance::<u64>(usize::try_from(args.points).unwrap());
            // SAFETY: `wait_timeline` passes valid pointers to one handle and point.
            assert_eq!(unsafe { *handle_ptr }, 7);
            // SAFETY: `wait_timeline` passes valid pointers to one handle and point.
            assert_eq!(unsafe { *point_ptr }, 88);
            Ok(())
        }
    }

    impl DeviceFile for FakeDevice {
        unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
            self.seen_cmds.borrow_mut().push(cmd);
            match cmd {
                DRM_IOCTL_SYNCOBJ_CREATE => {
                    // SAFETY: test double receives `&mut DrmSyncobjCreate` from `call`.
                    let args = unsafe { &mut *arg.cast::<DrmSyncobjCreate>() };
                    args.handle = if args.flags == DRM_SYNCOBJ_CREATE_SIGNALED {
                        11
                    } else {
                        7
                    };
                    Ok(())
                }
                DRM_IOCTL_SYNCOBJ_DESTROY => {
                    // SAFETY: test double receives `&mut DrmSyncobjDestroy` from `call`.
                    let args = unsafe { &*arg.cast::<DrmSyncobjDestroy>() };
                    assert_eq!(args.handle, 7);
                    assert_eq!(args.pad, 0);
                    Ok(())
                }
                DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD => {
                    // SAFETY: test double receives `&mut DrmSyncobjHandle` from `call`.
                    let args = unsafe { &mut *arg.cast::<DrmSyncobjHandle>() };
                    assert_eq!(args.handle, 11);
                    assert_eq!(args.flags, 0);
                    let fd = self.export_fd.borrow_mut().take().unwrap();
                    args.fd = fd.into_raw_fd();
                    Ok(())
                }
                DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE => {
                    // SAFETY: test double receives `&mut DrmSyncobjHandle` from `call`.
                    let args = unsafe { &mut *arg.cast::<DrmSyncobjHandle>() };
                    assert_eq!(args.flags, 0);
                    assert!(args.fd >= 0);
                    args.handle = 42;
                    Ok(())
                }
                DRM_IOCTL_SYNCOBJ_TRANSFER => {
                    // SAFETY: test double receives `&mut DrmSyncobjTransfer` from `call`.
                    let args = unsafe { &*arg.cast::<DrmSyncobjTransfer>() };
                    assert_eq!(
                        (
                            args.src_handle,
                            args.src_point,
                            args.dst_handle,
                            args.dst_point
                        ),
                        (1, 10, 2, 20)
                    );
                    Ok(())
                }
                DRM_IOCTL_SYNCOBJ_SIGNAL => {
                    // SAFETY: test double receives `&mut DrmSyncobjArray` from `call`.
                    let args = unsafe { &*arg.cast::<DrmSyncobjArray>() };
                    assert_eq!(args.count_handles, 1);
                    let handle_ptr = std::ptr::with_exposed_provenance::<u32>(
                        usize::try_from(args.handles).unwrap(),
                    );
                    // SAFETY: `signal_binary` passes a valid pointer to one `u32` handle.
                    assert_eq!(unsafe { *handle_ptr }, 7);
                    Ok(())
                }
                DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL => {
                    // SAFETY: test double receives `&mut DrmSyncobjTimelineArray` from `call`.
                    let args = unsafe { &*arg.cast::<DrmSyncobjTimelineArray>() };
                    assert_eq!(args.count_handles, 1);
                    let handle_ptr = std::ptr::with_exposed_provenance::<u32>(
                        usize::try_from(args.handles).unwrap(),
                    );
                    let point_ptr = std::ptr::with_exposed_provenance::<u64>(
                        usize::try_from(args.points).unwrap(),
                    );
                    // SAFETY: `signal_timeline` passes valid pointers to one handle and point.
                    assert_eq!(unsafe { *handle_ptr }, 7);
                    // SAFETY: `signal_timeline` passes valid pointers to one handle and point.
                    assert_eq!(unsafe { *point_ptr }, 99);
                    Ok(())
                }
                DRM_IOCTL_SYNCOBJ_QUERY => {
                    let mut eintr = self.query_eintr_once.borrow_mut();
                    if *eintr {
                        *eintr = false;
                        return Err(Errno::EINTR);
                    }
                    // SAFETY: test double receives `&mut DrmSyncobjTimelineArray` from `call`.
                    let args = unsafe { &*arg.cast::<DrmSyncobjTimelineArray>() };
                    assert_eq!(args.count_handles, 1);
                    let point_ptr = std::ptr::with_exposed_provenance_mut::<u64>(
                        usize::try_from(args.points).unwrap(),
                    );
                    // SAFETY: `query_timeline` passes a valid writable pointer to one `u64`.
                    unsafe {
                        *point_ptr = 123;
                    }
                    Ok(())
                }
                // SAFETY: test double receives `&mut DrmSyncobjTimelineWait` from `call`.
                DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT => unsafe { self.timeline_wait_ioctl(arg) },
                DRM_IOCTL_SYNCOBJ_EVENTFD => {
                    // SAFETY: test double receives `&mut DrmSyncobjEventfd` from `call`.
                    let args = unsafe { &*arg.cast::<DrmSyncobjEventfd>() };
                    assert_eq!(args.handle, 7);
                    assert_eq!(args.flags, 0);
                    assert_eq!(args.point, 55);
                    assert!(args.fd >= 0);
                    Ok(())
                }
                _ => Err(Errno::EINVAL),
            }
        }
    }

    #[test]
    fn wraps_every_syncobj_ioctl() {
        let device = FakeDevice::new();
        let (left, right) = UnixStream::pair().unwrap();
        let right_fd = OwnedFd::from(right);
        let expected_raw = right_fd.as_raw_fd();
        *device.export_fd.borrow_mut() = Some(right_fd);

        assert_eq!(create(&device, false), Ok(7));
        assert_eq!(create(&device, true), Ok(11));
        assert_eq!(destroy(&device, 7), Ok(()));
        let exported = handle_to_fd(&device, 11).unwrap();
        assert_eq!(exported.as_raw_fd(), expected_raw);
        assert_eq!(fd_to_handle(&device, left.as_fd()), Ok(42));
        assert_eq!(transfer_point(&device, 1, 10, 2, 20), Ok(()));
        assert_eq!(signal_binary(&device, 7), Ok(()));
        assert_eq!(signal_timeline(&device, 7, 99), Ok(()));
        assert_eq!(query_timeline(&device, 7), Ok(123));
        assert_eq!(wait_timeline(&device, 7, 88), Ok(()));
        assert_eq!(
            device
                .seen_cmds
                .borrow()
                .iter()
                .filter(|&&cmd| cmd == DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT)
                .count(),
            2,
            "wait_timeline must retry once on EINTR"
        );
        *device.wait_error.borrow_mut() = Some(Errno::EIO);
        assert_eq!(wait_timeline(&device, 7, 88), Err(Errno::EIO));
        assert_eq!(register_eventfd(&device, 7, 55, left.as_fd()), Ok(()));
    }
}
