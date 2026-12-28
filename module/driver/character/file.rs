// SPDX-License-Identifier: GPL-2.0-only

//! The open files of the character devices, whose ioctls cross to the matching host file. Such a
//! file has no objects, syncobjs, queues or VMs: its ioctls carry their arguments alone.

use core::convert::Infallible;

use ftlproxy_core::character::called_ioctl;
use ftlproxy_core::driver::DriverState;
use ftlproxy_core::walk::{
    CallerMemory, Completion, DeviceFact, FactObject, MemoryObject, ObjectFact, Queue,
};
use ftlproxy_guest::readiness::Readiness;
use ftlproxy_guest::session::FileSession;
use ftlproxy_guest::{CallerObject, NewObject, Submitted, Vm, VmMap};
use ftlproxy_uapi::{drm, ioc_returns, ioc_size};
use ftlproxy_vm::{List, Mapping};
use ftlproxy_wire::session::{Fence, ObjectId, QueueId, SessionVm};
use ftlproxy_wire::{Buffer, Errno, OutOfMemory, SessionId};
use kernel::alloc::KVVec;
use kernel::error::from_result;
use kernel::new_mutex;
use kernel::prelude::*;
use kernel::sync::Mutex;
use kernel::types::Opaque;
use kernel::uaccess::{UserPtr, UserSlice};

use super::inode::FileInode;
use super::mapping::{FileMaps, FilePlace};
use super::{CharacterDevice, Forwarding};
use crate::errno::error;
use crate::file_ref::FileRef;
use crate::forward::{session_of, Caller, Calls, Guest};
use crate::link::{Bytes, Link};
use crate::sys;

#[pin_data]
pub(crate) struct CharacterFile {
    pub(super) forwarding: Forwarding,
    #[pin]
    pub(super) session: Mutex<FileSession>,
    #[pin]
    driver_state: Mutex<DriverState>,
    #[pin]
    pub(super) maps: Mutex<FileMaps>,
    #[pin]
    pub(super) place: Mutex<FilePlace>,
    #[pin]
    pub(super) readiness: Mutex<Readiness>,
    pub(super) inode: FileInode,
}

impl CharacterFile {
    fn ioctl(&self, cmd: u32, user: UserPtr) -> Result {
        let forwarding = &self.forwarding;
        let nr = called_ioctl(&forwarding.registry, cmd).ok_or(ENOTTY)?;
        let len = ioc_size(cmd);
        let takes = (cmd >> drm::_IOC_DIRSHIFT) & drm::_IOC_DIRMASK & drm::_IOC_WRITE != 0;
        let (reader, mut writer) = UserSlice::new(user, len).reader_writer();
        let mut args = KVVec::new();
        if takes {
            reader.read_all(&mut args, GFP_KERNEL)?;
        } else {
            args.resize(len, 0, GFP_KERNEL)?;
        }
        let mut calls = Calls {
            link: &forwarding.link,
            file: forwarding.file,
            session: &self.session,
            memory: None,
            frame: None,
        };
        let mut objectless = Objectless {
            link: &forwarding.link,
            driver_state: &self.driver_state,
        };
        let mut guest = Guest {
            ram: forwarding.ram,
            used: &forwarding.used,
        };
        ftlproxy_guest::forward::<_, _, _, _, Bytes>(
            &forwarding.registry,
            &mut calls,
            &mut objectless,
            &mut Caller,
            &mut guest,
            nr,
            &mut args,
        )
        .map_err(error)?;
        if ioc_returns(cmd) {
            writer.write_slice(&args)?;
        }
        Ok(())
    }

    fn close(&self) {
        self.end_readiness();
        self.unregister();
        if let Some(session) = self.session.lock().close() {
            self.forwarding.link.close_session(session);
        }
    }

    /// # Safety
    ///
    /// `file` is a file that [`ftlproxy_character_open`] opened, and that is open.
    pub(super) unsafe fn of<'a>(file: *mut sys::file) -> &'a CharacterFile {
        // SAFETY: the caller vouches for the file, whose private data the open set.
        unsafe { &*(*file).private_data.cast::<CharacterFile>() }
    }
}

/// The session of the file of a character device on `link` that the caller holds as `fd`, which
/// opens on the host for a file without one yet, or `None` for a descriptor of any other file.
///
/// # Errors
///
/// Fails with the error of opening the session, or with `ECANCELED` for a file whose session ended.
pub(crate) fn session_of_descriptor(link: &Link, fd: u32) -> Result<Option<SessionId>, Errno> {
    let Ok(file) = FileRef::get(fd) else {
        return Ok(None);
    };
    // SAFETY: the reference keeps the file open while the shim reads its operations.
    let opened = unsafe { sys::ftlproxy_character_file_of(file.as_ptr()) }.cast::<CharacterFile>();
    // SAFETY: a file with the operations of the character devices has the `CharacterFile` that its
    // open set as its private data, which its release frees only after the reference is gone.
    let Some(opened) = (unsafe { opened.as_ref() }) else {
        return Ok(None);
    };
    let forwarding = &opened.forwarding;
    if !core::ptr::eq(&*forwarding.link, link) {
        return Ok(None);
    }
    session_of(&forwarding.link, forwarding.file, &opened.session).map(Some)
}

/// # Safety
///
/// `inode` is the node of a character device that `Registered::new` added, and `file` is a file
/// that opens on it, as `chrdev_open` passes them.
#[no_mangle]
unsafe extern "C" fn ftlproxy_character_open(
    inode: *mut sys::inode,
    file: *mut sys::file,
) -> c_int {
    from_result(|| {
        // SAFETY: `chrdev_open` holds the cdev of the node, which `Registered::new` added as the
        // cdev of a character device, while it opens the file (`chrdev_open` in `fs/char_dev.c` of
        // Linux 7.3.5, checked on 2026-12-18).
        let device = unsafe {
            &*kernel::container_of!(
                (*inode).__bindgen_anon_5.i_cdev.cast::<Opaque<sys::cdev>>(),
                CharacterDevice,
                cdev
            )
        };
        let inode = FileInode::new()?;
        let opened = KBox::pin_init(
            pin_init!(CharacterFile {
                forwarding: device.forwarding.clone(),
                session <- new_mutex!(FileSession::Unopened),
                driver_state <- new_mutex!(DriverState::default()),
                maps <- new_mutex!(FileMaps::default()),
                place <- new_mutex!(FilePlace::default()),
                readiness <- new_mutex!(Readiness::default()),
                inode,
            }),
            GFP_KERNEL,
        )?;
        // SAFETY: the file is the open's alone, and the release takes the pinned file back, which
        // stays at its address until then. The address space is the one of the inode of the file,
        // which outlives every mapping of the file, since each holds the file open.
        unsafe {
            (*file).f_mapping = opened.inode.address_space();
            (*file).private_data = KBox::into_raw(Pin::into_inner_unchecked(opened)).cast();
        }
        Ok(0)
    })
}

/// # Safety
///
/// `file` is a file that [`ftlproxy_character_open`] opened, and that closes.
#[no_mangle]
unsafe extern "C" fn ftlproxy_character_release(
    inode: *mut sys::inode,
    file: *mut sys::file,
) -> c_int {
    // SAFETY: the open boxed the pinned file into the private data, and no call of the file runs
    // any longer. The file goes back to the address space of its node before the inode of the
    // file goes.
    let opened = unsafe {
        (*file).f_mapping = (*inode).i_mapping;
        KBox::from_raw((*file).private_data.cast::<CharacterFile>())
    };
    opened.close();
    drop(opened);
    0
}

/// # Safety
///
/// `file` is a file that [`ftlproxy_character_open`] opened, and `vma` a new mapping of it, as
/// `mmap_file` passes them.
#[no_mangle]
unsafe extern "C" fn ftlproxy_character_mmap(
    file: *mut sys::file,
    vma: *mut sys::vm_area_struct,
) -> c_int {
    from_result(|| {
        // SAFETY: the caller vouches for the file.
        unsafe { CharacterFile::of(file) }.mmap(vma)?;
        Ok(0)
    })
}

/// # Safety
///
/// `file` is a file that [`ftlproxy_character_open`] opened, during an ioctl call with the command
/// `cmd` and the argument `arg`.
#[no_mangle]
unsafe extern "C" fn ftlproxy_character_ioctl(
    file: *mut sys::file,
    cmd: c_uint,
    arg: c_ulong,
) -> c_long {
    from_result(|| {
        // SAFETY: the caller vouches for the file.
        unsafe { CharacterFile::of(file) }.ioctl(cmd, UserPtr::from_addr(arg))?;
        Ok(0)
    })
}

/// # Safety
///
/// `file` is a file that [`ftlproxy_character_open`] opened, during an ioctl call from a 32-bit
/// caller with the command `cmd` and the argument `arg`.
#[cfg(CONFIG_COMPAT)]
#[no_mangle]
unsafe extern "C" fn ftlproxy_character_compat_ioctl(
    file: *mut sys::file,
    cmd: c_uint,
    arg: c_ulong,
) -> c_long {
    from_result(|| {
        let compat = u32::try_from(arg).map_err(|_| EFAULT)?;
        // SAFETY: safe code cannot call C, and `compat_ptr` does not have preconditions.
        let user = UserPtr::from_ptr(unsafe { sys::ftlproxy_compat_ptr(compat) });
        // SAFETY: the caller vouches for the file.
        unsafe { CharacterFile::of(file) }.ioctl(cmd, user)?;
        Ok(0)
    })
}

type Entries = (
    unsafe extern "C" fn(*mut sys::inode, *mut sys::file) -> c_int,
    unsafe extern "C" fn(*mut sys::inode, *mut sys::file) -> c_int,
    unsafe extern "C" fn(*mut sys::file, c_uint, c_ulong) -> c_long,
    unsafe extern "C" fn(*mut sys::file, *mut sys::vm_area_struct) -> c_int,
);

const _: [Entries; 2] = [
    (
        sys::ftlproxy_character_open,
        sys::ftlproxy_character_release,
        sys::ftlproxy_character_ioctl,
        sys::ftlproxy_character_mmap,
    ),
    (
        ftlproxy_character_open,
        ftlproxy_character_release,
        ftlproxy_character_ioctl,
        ftlproxy_character_mmap,
    ),
];

#[cfg(CONFIG_COMPAT)]
const _: [unsafe extern "C" fn(*mut sys::file, c_uint, c_ulong) -> c_long; 2] = [
    sys::ftlproxy_character_compat_ioctl,
    ftlproxy_character_compat_ioctl,
];

/// The objects, syncobjs, queues and VMs of a file of a character device on `link`, which has
/// none.
struct Objectless<'a> {
    link: &'a Link,
    driver_state: &'a Mutex<DriverState>,
}

impl ftlproxy_guest::File for Objectless<'_> {
    type Vms = NoVms;
    type Pinned = Infallible;

    fn vms<R>(&mut self, f: impl FnOnce(&mut NoVms) -> R) -> R {
        f(&mut NoVms)
    }

    fn serialize(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn object(&mut self, _: u32) -> Result<ObjectId, Errno> {
        Err(Errno::ENOENT)
    }

    fn held(&mut self, _: ObjectId) -> Option<Infallible> {
        None
    }

    fn allocate<B: Buffer>(&mut self, _: NewObject, _: &mut B) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn created(&mut self, _: ObjectId) {}

    fn caller_memory<B: Buffer>(
        &mut self,
        _: CallerMemory,
        _: &mut B,
    ) -> Result<CallerObject<Infallible>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn memory_created(
        &mut self,
        pinned: Infallible,
        _: SessionId,
        _: ObjectId,
    ) -> Result<(), Errno> {
        match pinned {}
    }

    fn caller_object(&mut self, _: CallerMemory) -> Option<MemoryObject> {
        None
    }

    fn driver_state(&mut self) -> DriverState {
        *self.driver_state.lock()
    }

    fn set_driver_state(&mut self, state: DriverState) {
        *self.driver_state.lock() = state;
    }

    fn handle(&mut self) -> Result<u32, Errno> {
        Err(Errno::EIO)
    }

    fn object_fact(&mut self, _: FactObject, _: ObjectFact) -> Result<u64, Errno> {
        Err(Errno::ENOENT)
    }

    /// Fails with `EINVAL`: a character device is no DRM device.
    fn device_fact(&mut self, _: DeviceFact) -> Result<u32, Errno> {
        Err(Errno::EINVAL)
    }

    fn character_file(&mut self, fd: u32) -> Result<Option<SessionId>, Errno> {
        session_of_descriptor(self.link, fd)
    }

    fn queue(&mut self, _: QueueId) -> Result<Queue, Errno> {
        Err(Errno::ENOENT)
    }

    fn queue_banned(&mut self, _: QueueId) -> Result<bool, Errno> {
        Err(Errno::ENOENT)
    }

    fn ban_queue(&mut self, _: QueueId) {}

    fn reserve_queue(&mut self) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn add_queue(&mut self, _: QueueId, _: Queue) -> Result<(), Errno> {
        Err(Errno::EIO)
    }

    fn add_bind_queue(&mut self, _: QueueId) -> Result<(), Errno> {
        Err(Errno::EIO)
    }

    fn idle(&mut self, _: QueueId) -> Result<(), Errno> {
        Ok(())
    }

    fn wait_fence(&mut self, _: Fence) -> Result<(), Errno> {
        Ok(())
    }

    fn remove_queue(&mut self, _: QueueId) {}

    fn host_fence(&mut self, _: u32, _: Option<u64>) -> Result<Option<Fence>, Errno> {
        Err(Errno::ENOENT)
    }

    fn wait(&mut self, _: u32, _: Option<u64>) -> Result<(), Errno> {
        Err(Errno::ENOENT)
    }

    fn signal(&mut self, _: u32, _: Option<u64>) -> Result<(), Errno> {
        Err(Errno::ENOENT)
    }

    fn reserve_proxy(&mut self) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn signal_all(&mut self, _: Submitted) -> Result<(), Errno> {
        Ok(())
    }
}

/// The VMs of a file of a character device, which has none.
struct NoVms;

impl VmMap for NoVms {
    type Mappings = NoMappings;

    fn get(&mut self, _: SessionVm) -> Option<&mut Vm<NoMappings>> {
        None
    }

    fn reserve(&mut self) -> Result<(), OutOfMemory> {
        Err(OutOfMemory)
    }

    fn insert(&mut self, _: SessionVm, _: Completion) -> Result<(), OutOfMemory> {
        Err(OutOfMemory)
    }

    fn remove(&mut self, _: SessionVm) {}
}

enum NoMappings {}

impl List for NoMappings {
    type Object = Infallible;

    fn mappings(&self) -> &[Mapping<Infallible>] {
        match *self {}
    }

    fn reserve(&mut self, _: usize) -> Result<(), OutOfMemory> {
        match *self {}
    }

    fn insert(&mut self, _: usize, _: Mapping<Infallible>) -> Result<(), OutOfMemory> {
        match *self {}
    }

    fn retain(&mut self, _: impl FnMut(&Mapping<Infallible>) -> bool) {
        match *self {}
    }
}
