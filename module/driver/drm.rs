// SPDX-License-Identifier: GPL-2.0-only

//! The DRM device of a forwarded GPU.

use core::any::TypeId;
use core::marker::PhantomData;
use core::ptr::NonNull;

use ftlproxy_uapi::drm::{DRM_COMMAND_BASE, DRM_COMMAND_END};
use ftlproxy_uapi::{ioc_size, is_indexed, Ioctl};
use kernel::error::{from_err_ptr, to_result};
use kernel::prelude::*;
use kernel::str::CString;

use crate::sys;

mod ioctl_entry;

/// The identity of a DRM driver, as `DRM_IOCTL_VERSION` reports it.
pub struct Version {
    /// The name, by which userspace selects its driver.
    pub name: CString,
    /// The description.
    pub desc: CString,
    /// The major version.
    pub major: c_int,
    /// The minor version.
    pub minor: c_int,
    /// The patch level.
    pub patchlevel: c_int,
}

/// What a DRM device does with the files that userspace opens on it and their ioctls.
pub trait Files: Send + Sync + 'static {
    /// The state of one open file.
    type File: Send + Sync + 'static;

    /// The state of a file that userspace opens. An error fails the open.
    fn open(&self) -> impl PinInit<Self::File, Error>;

    /// Whether the callee of the ioctl `nr` in the ioctl table of the device uses as many argument
    /// bytes as the command of the call encodes.
    fn is_caller_sized(&self, nr: u32) -> bool;

    /// Handles the ioctl `nr` of `file`.
    fn ioctl(&self, file: &Self::File, drm_file: DrmFile<'_>, nr: u32, args: &mut [u8]) -> Result;

    /// Readies the object `handle` of `file` to leave it as a dma-buf, which the DRM core makes
    /// once this returns. An error fails the export.
    fn exporting(&self, file: &Self::File, drm_file: DrmFile<'_>, handle: u32) -> Result;

    /// Readies `object` for `file`, which gets a handle of it, as the file that created it or as
    /// another one that imports it. An error fails the handle.
    fn object_opened(
        &self,
        file: &Self::File,
        drm_file: DrmFile<'_>,
        object: NonNull<sys::drm_gem_object>,
    ) -> Result;

    /// Ends `file`, which userspace closed.
    fn close(&self, file: &Self::File);
}

/// The DRM file of an ioctl, for as long as the ioctl runs.
#[derive(Clone, Copy)]
pub struct DrmFile<'a> {
    drm: *mut sys::drm_device,
    file: *mut sys::drm_file,
    ioctl: PhantomData<&'a sys::drm_file>,
}

impl DrmFile<'_> {
    /// The device, which is valid while the ioctl runs.
    pub fn drm(&self) -> *mut sys::drm_device {
        self.drm
    }

    /// The file, which is open while the ioctl runs.
    pub fn file(&self) -> *mut sys::drm_file {
        self.file
    }
}

const MODESET_SO_THAT_MESA_LISTS_NO_DISPLAYS: u32 = sys::drm_driver_feature_DRIVER_MODESET;

const FEATURES: u32 = sys::drm_driver_feature_DRIVER_GEM
    | MODESET_SO_THAT_MESA_LISTS_NO_DISPLAYS
    | sys::drm_driver_feature_DRIVER_RENDER
    | sys::drm_driver_feature_DRIVER_SYNCOBJ
    | sys::drm_driver_feature_DRIVER_SYNCOBJ_TIMELINE;

const MAX_COMMANDS: usize = (DRM_COMMAND_END - DRM_COMMAND_BASE) as usize;

const IOCTL_FLAGS: sys::drm_ioctl_flags = sys::drm_ioctl_flags_DRM_RENDER_ALLOW;

/// A registered DRM device. Dropping it unplugs the device.
pub struct Registration(NonNull<sys::drm_device>);

impl Registration {
    /// # Safety
    ///
    /// `parent` is a valid device.
    pub unsafe fn new<F: Files>(
        parent: *mut sys::device,
        version: &Version,
        files: F,
        commands: &'static [Option<Ioctl>],
    ) -> Result<Self> {
        // SAFETY: the parent is valid.
        let drm = unsafe { alloc(parent, version, files, commands) }?;
        // SAFETY: the device is allocated and not registered.
        if let Err(error) = to_result(unsafe { sys::drm_dev_register(drm.as_ptr(), 0) }) {
            // SAFETY: the reference of the allocation is the only one.
            unsafe { sys::drm_dev_put(drm.as_ptr()) };
            return Err(error);
        }
        Ok(Self(drm))
    }
}

// SAFETY: the registration only unplugs and puts the device when it drops, which the DRM core
// allows from any thread.
unsafe impl Send for Registration {}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: the device is registered, and the registration has a reference of it.
        unsafe {
            sys::drm_dev_unplug(self.0.as_ptr());
            sys::drm_dev_put(self.0.as_ptr());
        }
    }
}

/// # Safety
///
/// `parent` is a valid device.
unsafe fn alloc<F: Files>(
    parent: *mut sys::device,
    version: &Version,
    files: F,
    commands: &'static [Option<Ioctl>],
) -> Result<NonNull<sys::drm_device>> {
    let driver = KBox::into_raw(Driver::new(version, files, commands)?);
    // SAFETY: the parent is valid and the driver complete. The device is the whole allocation.
    let allocated = from_err_ptr(unsafe {
        sys::__drm_dev_alloc(
            parent,
            &raw const (*driver).head.raw,
            size_of::<sys::drm_device>(),
            0,
        )
    });
    let drm = match allocated {
        // SAFETY: the allocation returns a device or an error, never null.
        Ok(drm) => unsafe { NonNull::new_unchecked(drm.cast::<sys::drm_device>()) },
        Err(error) => {
            // SAFETY: there is no device, so nothing refers to the driver.
            drop(unsafe { KBox::from_raw(driver) });
            return Err(error);
        }
    };
    // SAFETY: the device is valid. Its release calls `release_driver` with the driver.
    let added = to_result(unsafe {
        sys::__drmm_add_action(
            drm.as_ptr(),
            Some(release_driver::<F>),
            driver.cast(),
            c"ftlproxy driver".as_ptr().cast(),
        )
    });
    if let Err(error) = added {
        // SAFETY: the reference of the allocation is the only one, and the device goes before
        // the driver it refers to.
        unsafe {
            sys::drm_dev_put(drm.as_ptr());
            drop(KBox::from_raw(driver));
        }
        return Err(error);
    }
    // SAFETY: the device is valid and not registered. Its release cleans the mode configuration up
    // before it releases the driver, whose functions the configuration points to, because the
    // device releases in the reverse order of the actions added.
    let configured = to_result(unsafe { sys::drmm_mode_config_init(drm.as_ptr()) });
    if let Err(error) = configured {
        // SAFETY: the reference of the allocation is the only one. Its release drops the driver.
        unsafe { sys::drm_dev_put(drm.as_ptr()) };
        return Err(error);
    }
    // SAFETY: the device is valid and not registered, and the driver lives as long as the device.
    unsafe { (*drm.as_ptr()).mode_config.funcs = &raw const (*driver).mode_config };
    Ok(drm)
}

type ObjectOpened =
    unsafe fn(*mut sys::drm_device, *mut sys::drm_file, NonNull<sys::drm_gem_object>) -> c_int;

#[repr(C)]
struct Head {
    raw: sys::drm_driver,
    object_opened: ObjectOpened,
    caller_sized: ioctl_entry::CallerSized,
    type_id: TypeId,
}

impl Head {
    /// # Safety
    ///
    /// `drm` is a device that `alloc` allocated.
    unsafe fn of<'a>(drm: *const sys::drm_device) -> &'a Head {
        // SAFETY: safe code cannot read through raw pointers from the kernel. The caller
        // guarantees that `alloc` allocated the device, so the `driver` field of the device points
        // to the `raw` field at the start of the `Head` at the start of a `Driver`, which lives as
        // long as the device.
        unsafe { &*(*drm).driver.cast::<Head>() }
    }
}

/// # Safety
///
/// `file` is an open DRM file.
unsafe fn device_of(file: *const sys::drm_file) -> *mut sys::drm_device {
    // SAFETY: safe code cannot read through raw pointers from the kernel. An open DRM file points
    // to a minor, which points to the device, and both live while the file is open
    // (`drm_minor_acquire` and `drm_minor_release` in `drivers/gpu/drm/drm_drv.c` of Linux 7.3.5,
    // checked on 2026-12-17).
    unsafe { (*(*file).minor).dev }
}

#[repr(C)]
struct Driver<F: Files> {
    head: Head,
    ioctls: KVec<sys::drm_ioctl_desc>,
    commands: &'static [Option<Ioctl>],
    mode_config: sys::drm_mode_config_funcs,
    files: F,
    _name: CString,
    _desc: CString,
}

macro_rules! calls {
    ($files:ty; $($index:literal)*) => {
        [$(Some(call::<$files, $index>)),*]
    };
}

impl<F: Files> Driver<F> {
    const CALLS: [sys::drm_ioctl_t; MAX_COMMANDS] = calls!(F;
        0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33
        34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63 64
        65 66 67 68 69 70 71 72 73 74 75 76 77 78 79 80 81 82 83 84 85 86 87 88 89 90 91 92 93 94 95
    );

    fn new(version: &Version, files: F, commands: &'static [Option<Ioctl>]) -> Result<KBox<Self>> {
        let name = CString::try_from(&*version.name)?;
        let desc = CString::try_from(&*version.desc)?;
        let (ioctls, caller_sized) = Self::ioctl_tables(commands, &files)?;
        let raw = sys::drm_driver {
            driver_features: FEATURES,
            num_ioctls: c_int::try_from(ioctls.len())?,
            ioctls: ioctls.as_ptr(),
            open: Some(open::<F>),
            postclose: Some(postclose::<F>),
            prime_handle_to_fd: Some(prime_handle_to_fd::<F>),
            // SAFETY: the shim has no precondition.
            fops: unsafe { sys::ftlproxy_gem_fops() },
            name: name.as_char_ptr().cast_mut(),
            desc: desc.as_char_ptr().cast_mut(),
            major: version.major,
            minor: version.minor,
            patchlevel: version.patchlevel,
            ..Default::default()
        };
        Ok(KBox::new(
            Self {
                head: Head {
                    raw,
                    object_opened: object_opened_by::<F>,
                    caller_sized,
                    type_id: TypeId::of::<F>(),
                },
                ioctls,
                commands,
                mode_config: sys::drm_mode_config_funcs {
                    fb_create: Some(fb_create),
                    ..Default::default()
                },
                files,
                _name: name,
                _desc: desc,
            },
            GFP_KERNEL,
        )?)
    }

    fn ioctl_tables(
        commands: &[Option<Ioctl>],
        files: &F,
    ) -> Result<(KVec<sys::drm_ioctl_desc>, ioctl_entry::CallerSized)> {
        if commands.len() > MAX_COMMANDS || !is_indexed(commands) {
            return Err(EINVAL);
        }
        let mut ioctls = KVec::with_capacity(commands.len(), GFP_KERNEL)?;
        let mut caller_sized = KVec::with_capacity(commands.len(), GFP_KERNEL)?;
        for (command, call) in commands.iter().zip(Self::CALLS) {
            let sized_by_caller = command.is_some_and(|command| files.is_caller_sized(command.nr));
            let desc = match command {
                Some(command) if !sized_by_caller => sys::drm_ioctl_desc {
                    cmd: command.cmd,
                    flags: IOCTL_FLAGS,
                    func: call,
                    name: command.name.as_ptr().cast(),
                },
                Some(_) | None => sys::drm_ioctl_desc::default(),
            };
            ioctls.push(desc, GFP_KERNEL)?;
            caller_sized.push(sized_by_caller, GFP_KERNEL)?;
        }
        Ok((ioctls, ioctl_entry::CallerSized::new::<F>(caller_sized)))
    }

    /// # Safety
    ///
    /// `drm` is a valid device that `alloc` allocated with files `F`.
    unsafe fn of<'a>(drm: *const sys::drm_device) -> &'a Self {
        // SAFETY: the driver of the device is the `raw` part at the start of a `Driver<F>`, which
        // lives as long as the device.
        unsafe { &*(*drm).driver.cast::<Self>() }
    }

    /// # Safety
    ///
    /// `drm` is a valid device that `alloc` allocated with files `F`, and `file` one of its open
    /// files.
    unsafe fn file<'a>(
        drm: *const sys::drm_device,
        file: *mut sys::drm_file,
    ) -> (&'a Self, &'a F::File) {
        // SAFETY: the caller vouches for the device, and for the file, whose state `open` stored.
        unsafe { (Driver::of(drm), &*(*file).driver_priv.cast::<F::File>()) }
    }
}

unsafe extern "C" fn release_driver<F: Files>(_drm: *mut sys::drm_device, driver: *mut c_void) {
    // SAFETY: `alloc` gave the device this driver, which the device releases once.
    drop(unsafe { KBox::from_raw(driver.cast::<Driver<F>>()) });
}

unsafe extern "C" fn fb_create(
    _drm: *mut sys::drm_device,
    _file: *mut sys::drm_file,
    _info: *const sys::drm_format_info,
    _mode_cmd: *const sys::drm_mode_fb_cmd2,
) -> *mut sys::drm_framebuffer {
    EINVAL.to_ptr()
}

unsafe extern "C" fn open<F: Files>(drm: *mut sys::drm_device, file: *mut sys::drm_file) -> c_int {
    // SAFETY: the DRM core opens files of a device of its driver.
    let files = &unsafe { Driver::<F>::of(drm) }.files;
    match KBox::pin_init(files.open(), GFP_KERNEL) {
        Ok(state) => {
            // SAFETY: the file is valid; `postclose` drops the state. The state does not move
            // from its address, as its pin requires.
            unsafe {
                (*file).driver_priv = KBox::into_raw(Pin::into_inner_unchecked(state)).cast()
            };
            0
        }
        Err(error) => error.to_errno(),
    }
}

unsafe extern "C" fn postclose<F: Files>(drm: *mut sys::drm_device, file: *mut sys::drm_file) {
    // SAFETY: `open` stored the state in the file, and nothing else frees it.
    let state = unsafe { KBox::from_raw((*file).driver_priv.cast::<F::File>()) };
    // SAFETY: the file belongs to a device of the driver.
    unsafe { Driver::<F>::of(drm) }.files.close(&state);
}

/// # Safety
///
/// `drm` is a device that `alloc` allocated with files `F`, and `file` an open file of `drm`
/// during an ioctl call that passes `data`, which points to at least as many bytes as the command
/// at `INDEX` in the ioctl table encodes.
unsafe extern "C" fn call<F: Files, const INDEX: usize>(
    drm: *mut sys::drm_device,
    data: *mut c_void,
    file: *mut sys::drm_file,
) -> c_int {
    // SAFETY: the DRM core passes the device as a raw pointer, and the caller guarantees that
    // `alloc` allocated it with files `F`.
    let Some(ioctl) = unsafe { Driver::<F>::of(drm) }.commands[INDEX] else {
        return EINVAL.to_errno();
    };
    // SAFETY: the DRM core passes the argument bytes as an untyped pointer, and the caller
    // guarantees that it points to at least as many bytes as `ioctl.cmd` encodes. `drm_ioctl`
    // reads them again only after this function returns (`drm_ioctl` in
    // `drivers/gpu/drm/drm_ioctl.c` of Linux 7.3.5, checked on 2026-12-17).
    let args = unsafe { core::slice::from_raw_parts_mut(data.cast::<u8>(), ioc_size(ioctl.cmd)) };
    // SAFETY: the device and the file are raw pointers, and the caller guarantees that `alloc`
    // allocated `drm` with files `F` and that `file` is an open file of `drm` during an ioctl call.
    unsafe { run_ioctl::<F>(drm, file, ioctl.nr, args) }
}

/// # Safety
///
/// `drm` is a device that `alloc` allocated with files `F`, and `file` an open file of `drm`
/// during an ioctl call.
unsafe fn run_ioctl<F: Files>(
    drm: *mut sys::drm_device,
    file: *mut sys::drm_file,
    nr: u32,
    args: &mut [u8],
) -> c_int {
    // SAFETY: the device and the file are raw pointers. The caller guarantees that `alloc`
    // allocated `drm` with files `F` and that `file` is an open file of `drm`, so `open` stored the
    // state.
    let (driver, state) = unsafe { Driver::<F>::file(drm, file) };
    let drm_file = DrmFile {
        drm,
        file,
        ioctl: PhantomData,
    };
    match driver.files.ioctl(state, drm_file, nr, args) {
        Ok(()) => 0,
        Err(error) => error.to_errno(),
    }
}

unsafe extern "C" fn prime_handle_to_fd<F: Files>(
    drm: *mut sys::drm_device,
    file: *mut sys::drm_file,
    handle: u32,
    flags: u32,
    fd: *mut c_int,
) -> c_int {
    // SAFETY: the DRM core exports from an open file of a device of the driver.
    let (driver, state) = unsafe { Driver::<F>::file(drm, file) };
    let drm_file = DrmFile {
        drm,
        file,
        ioctl: PhantomData,
    };
    if let Err(error) = driver.files.exporting(state, drm_file, handle) {
        return error.to_errno();
    }
    // SAFETY: the device and the file are valid while their ioctl runs, and the DRM core passes
    // the descriptor to fill.
    unsafe { sys::drm_gem_prime_handle_to_fd(drm, file, handle, flags, fd) }
}

/// # Safety
///
/// `object` is a valid object of a device that `alloc` allocated, and `file` an open file of the
/// device.
pub(crate) unsafe extern "C" fn object_opened(
    object: *mut sys::drm_gem_object,
    file: *mut sys::drm_file,
) -> c_int {
    let Some(object) = NonNull::new(object) else {
        return EINVAL.to_errno();
    };
    // SAFETY: the caller vouches for the object and its device, whose driver is the `head` at the
    // start of a `Driver`, which lives as long as the device.
    unsafe {
        let drm = (*object.as_ptr()).dev;
        let head = (*drm).driver.cast::<Head>();
        ((*head).object_opened)(drm, file, object)
    }
}

/// # Safety
///
/// As for [`object_opened`], with a device that `alloc` allocated with files `F`.
unsafe fn object_opened_by<F: Files>(
    drm: *mut sys::drm_device,
    file: *mut sys::drm_file,
    object: NonNull<sys::drm_gem_object>,
) -> c_int {
    // SAFETY: the caller vouches for the device and the file.
    let (driver, state) = unsafe { Driver::<F>::file(drm, file) };
    let drm_file = DrmFile {
        drm,
        file,
        ioctl: PhantomData,
    };
    match driver.files.object_opened(state, drm_file, object) {
        Ok(()) => 0,
        Err(error) => error.to_errno(),
    }
}

/// # Safety
///
/// `file` is a valid open DRM file of a device created by this module, whose `file_operations`
/// match `ftlproxy_gem_fops`. The returned reference is valid only while `file` remains open.
pub(crate) unsafe fn files_of<'a, F: Files>(file: *mut sys::drm_file) -> Option<&'a F> {
    // SAFETY: the file is a raw pointer, and the caller guarantees that it is an open DRM file.
    let drm = unsafe { device_of(file) };
    // SAFETY: the device is a raw pointer, and the caller guarantees that `alloc` allocated it.
    let head = unsafe { Head::of(drm) };
    // SAFETY: the device is a raw pointer. `Driver::<F>::new` stores the type id of `F` only in the
    // head of a `Driver<F>`, so `alloc` allocated `drm` with files `F`.
    (head.type_id == TypeId::of::<F>()).then(|| unsafe { &Driver::<F>::of(drm).files })
}
