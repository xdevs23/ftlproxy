// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::thread::RawPthread;
use std::ptr::{self, NonNull};
use std::sync::Arc;

use ftlproxy_executor::errno;
use ftlproxy_host_driver::device_file::ioctl;
use ftlproxy_host_driver::{
    DeviceFile, HostVendorDriver, Mapped, Node, call, prime, wire_errno, wire_errno_from_raw,
};
use ftlproxy_uapi::drm::{
    DRM_IOCTL_GEM_CLOSE, DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_DESTROY,
    DRM_IOCTL_SYNCOBJ_EVENTFD, DRM_IOCTL_SYNCOBJ_QUERY, DrmGemClose, DrmSyncobjCreate,
    DrmSyncobjDestroy, DrmSyncobjEventfd, DrmSyncobjTimelineArray,
};
use ftlproxy_wire::Errno;
use rustix::mm::{MapFlags, ProtFlags};

/// # Safety
///
/// `CMD` takes `Self` as its argument struct, and the kernel does not access memory of the process
/// through any of its fields.
pub(crate) unsafe trait Plain {
    const CMD: u32;
}

// SAFETY: the handle and the flags.
unsafe impl Plain for DrmSyncobjCreate {
    const CMD: u32 = DRM_IOCTL_SYNCOBJ_CREATE;
}

// SAFETY: the handle and the padding.
unsafe impl Plain for DrmSyncobjDestroy {
    const CMD: u32 = DRM_IOCTL_SYNCOBJ_DESTROY;
}

// SAFETY: a handle, a point and a file descriptor.
unsafe impl Plain for DrmSyncobjEventfd {
    const CMD: u32 = DRM_IOCTL_SYNCOBJ_EVENTFD;
}

// SAFETY: the handle and the padding.
unsafe impl Plain for DrmGemClose {
    const CMD: u32 = DRM_IOCTL_GEM_CLOSE;
}

pub(crate) fn plain<T: Plain>(node: &dyn Node, arg: &mut T) -> Result<(), Errno> {
    // SAFETY: the kernel follows no field of the struct.
    unsafe { call(node, T::CMD, arg) }
}

pub(crate) fn timeline_point(node: &dyn Node, syncobj: u32) -> Result<u64, Errno> {
    let mut point = 0u64;
    let mut query = DrmSyncobjTimelineArray {
        handles: (&raw const syncobj).addr() as u64,
        points: (&raw mut point).addr() as u64,
        count_handles: 1,
        flags: 0,
    };
    loop {
        // SAFETY: the struct points to one handle and to one point.
        match unsafe { call(node, DRM_IOCTL_SYNCOBJ_QUERY, &mut query) } {
            Ok(()) => return Ok(point),
            Err(errno) if errno == Errno::EINTR => {}
            Err(errno) => return Err(errno),
        }
    }
}

pub(crate) struct RenderNode<V> {
    file: Arc<File>,
    memory: Arc<File>,
    wake: WakeSignal,
    vendor: V,
}

impl<V> RenderNode<V> {
    pub(crate) fn new(fd: OwnedFd, wake: WakeSignal, vendor: V) -> io::Result<RenderNode<V>> {
        let memory = File::options()
            .read(true)
            .write(true)
            .open("/proc/self/mem")?;
        Ok(RenderNode {
            file: Arc::new(File::from(fd)),
            memory: Arc::new(memory),
            wake,
            vendor,
        })
    }

    pub(crate) fn file(&self) -> &Arc<File> {
        &self.file
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WakeSignal(());

impl WakeSignal {
    /// # Errors
    ///
    /// Fails when the kernel rejects the handler.
    pub fn install() -> io::Result<WakeSignal> {
        extern "C" fn wake(_: libc::c_int) {}
        // SAFETY: a zeroed sigaction is a valid one: no flags, an empty mask and no handler.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = wake as *const () as libc::sighandler_t;
        // SAFETY: the mask is a field of the live `action`, which sigemptyset only writes.
        let _cannot_fail_on_a_valid_set = unsafe { libc::sigemptyset(&raw mut action.sa_mask) };
        // SAFETY: `action` is a valid sigaction whose handler does nothing, and no old action is
        // asked for.
        let installed =
            unsafe { libc::sigaction(libc::SIGUSR1, &raw const action, ptr::null_mut()) };
        if installed != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(WakeSignal(()))
    }

    fn interrupt(self, thread: RawPthread) -> Result<(), Errno> {
        let WakeSignal(()) = self;
        let thread = thread as libc::pthread_t;
        // SAFETY: the thread is not joined yet, so its id is valid.
        match unsafe { libc::pthread_kill(thread, libc::SIGUSR1) } {
            0 => Ok(()),
            error => Err(wire_errno_from_raw(error)),
        }
    }
}

impl<V: HostVendorDriver> DeviceFile for RenderNode<V> {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: the caller vouches for the argument.
        unsafe { ioctl(self.file.as_fd(), cmd, arg) }
    }
}

impl<V: HostVendorDriver> Node for RenderNode<V> {
    fn map(&self, handle: u32, size: u64) -> Result<Arc<dyn Mapped>, Errno> {
        let offset = self.vendor.mmap_offset(self, handle)?;
        let len = usize::try_from(size).map_err(|_| Errno::ENOMEM)?;
        Ok(Arc::new(Mmap::new(&*self.file, offset, len, &self.memory)?))
    }

    fn interrupt(&self, thread: RawPthread) -> Result<(), Errno> {
        self.wake.interrupt(thread)
    }

    fn handle_to_fd(&self, handle: u32) -> Result<OwnedFd, Errno> {
        prime::handle_to_fd(self.file.as_fd(), handle)
    }

    fn fd_to_handle(&self, buffer: BorrowedFd<'_>) -> Result<u32, Errno> {
        prime::fd_to_handle(self.file.as_fd(), buffer)
    }
}

// Linux 7.2.9, mm/memory.c `__access_remote_vm`, checked 2026-10-21: a copy through /proc/self/mem
// that fails in the `access` hook of the mapping fails with an error instead of raising SIGBUS.
pub(crate) struct Mmap {
    start: NonNull<u8>,
    len: usize,
    memory: Arc<File>,
}

// SAFETY: the mapping is memory that any thread may reach. Only the kernel copies its bytes.
unsafe impl Send for Mmap {}
// SAFETY: as for `Send`.
unsafe impl Sync for Mmap {}

impl Mmap {
    pub(crate) fn new(
        fd: impl AsFd,
        offset: u64,
        len: usize,
        memory: &Arc<File>,
    ) -> Result<Mmap, Errno> {
        let protection = ProtFlags::READ | ProtFlags::WRITE;
        let shared = MapFlags::SHARED;
        // SAFETY: a new mapping at an address that the kernel picks overlaps no memory in use.
        let start =
            unsafe { rustix::mm::mmap(ptr::null_mut(), len, protection, shared, fd, offset) }
                .map_err(wire_errno)?;
        Ok(Mmap {
            start: NonNull::new(start.cast()).ok_or(Errno::ENOMEM)?,
            len,
            memory: memory.clone(),
        })
    }

    fn at(&self, offset: usize, len: usize) -> u64 {
        assert!(
            offset.checked_add(len).is_some_and(|end| end <= self.len),
            "{len} bytes at {offset} lie outside a mapping of {}",
            self.len
        );
        (self.start.as_ptr().addr() + offset) as u64
    }
}

impl Mapped for Mmap {
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), Errno> {
        let at = self.at(offset, out.len());
        self.memory
            .read_exact_at(out, at)
            .map_err(|error| errno(&error))
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        let at = self.at(offset, bytes.len());
        self.memory
            .write_all_at(bytes, at)
            .map_err(|error| errno(&error))
    }

    fn address(&self, offset: usize) -> u64 {
        self.at(offset, 0)
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        // SAFETY: the mapping is this one, and no reference into it outlives it.
        let unmapped = unsafe { rustix::mm::munmap(self.start.as_ptr().cast(), self.len) };
        unmapped.expect("a whole mapping of this process unmaps");
    }
}

#[cfg(test)]
mod tests;
