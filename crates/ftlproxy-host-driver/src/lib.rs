// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::ffi::c_void;
use std::fmt;
use std::fs;
use std::num::NonZeroU64;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;

use ftlproxy_core::driver::Condition;
use ftlproxy_core::host::HostVendor;
use ftlproxy_log::CountedEngine;
use ftlproxy_wire::{Called, Errno, SessionFile};

use bind::{BindCompletion, MemoryBindError, MemoryBinder};
use character::CharacterFileUnknown;
use copy::{CopyEngine, CopyFailure};
use region::RegionSizeError;

pub mod bind;
pub mod character;
pub mod copy;
pub mod device_file;
mod errno;
pub mod prime;
pub mod region;
pub mod sweep;
pub mod syncobj;
pub mod unknown_device;

pub use errno::{wire_errno, wire_errno_from_io, wire_errno_from_raw};

pub trait DeviceFile {
    /// # Safety
    ///
    /// `arg` must point to as many argument bytes as `cmd` encodes, and every pointer in them to
    /// memory that the command may read or write, for as long as the ioctl runs.
    ///
    /// # Errors
    ///
    /// Fails with the error number of the ioctl.
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno>;
}

pub trait Node: DeviceFile + Send + Sync {
    /// # Errors
    ///
    /// Fails when the object cannot be mapped.
    fn map(&self, handle: u32, size: u64) -> Result<Arc<dyn Mapped>, Errno>;

    /// # Errors
    ///
    /// Fails when the thread cannot be signalled.
    fn interrupt(&self, thread: RawPthread) -> Result<(), Errno>;

    /// Exports the object `handle` as a dma-buf, as [`prime::handle_to_fd`] does.
    ///
    /// # Errors
    ///
    /// Fails with the error number of the driver, such as for an object that it does not export.
    fn handle_to_fd(&self, handle: u32) -> Result<OwnedFd, Errno>;

    /// Imports the dma-buf `buffer` as the handle of an object, as [`prime::fd_to_handle`] does: a
    /// node that has a handle for the dma-buf already gets that handle.
    ///
    /// # Errors
    ///
    /// Fails with the error number of the driver, such as for a file that is no dma-buf.
    fn fd_to_handle(&self, buffer: BorrowedFd<'_>) -> Result<u32, Errno>;

    /// Opens a separate DRM file description on the same render node with its own driver-private VM.
    ///
    /// # Errors
    ///
    /// Fails with `EOPNOTSUPP` for nodes that cannot be reopened, or with the error number of opening
    /// or checking the render node.
    fn reopen(&self) -> Result<Arc<dyn Node>, Errno>;
}

pub trait Mapped: Send + Sync {
    /// # Errors
    ///
    /// Fails if the memory cannot be reached.
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), Errno>;

    /// # Errors
    ///
    /// Fails if the memory cannot be reached.
    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), Errno>;

    fn address(&self, offset: usize) -> u64;
}

/// # Safety
///
/// `arg` must be the argument struct of `cmd`, and every pointer in it must point to memory that
/// the command may read or write, for as long as the ioctl runs.
///
/// # Panics
///
/// Panics unless `arg` has the size that `cmd` encodes.
///
/// # Errors
///
/// Fails with the error number of the ioctl.
pub unsafe fn call<T: ?Sized>(file: &dyn DeviceFile, cmd: u32, arg: &mut T) -> Result<(), Errno> {
    assert_eq!(
        size_of_val(arg),
        ftlproxy_uapi::ioc_size(cmd),
        "the argument of {cmd:#x} has another size than its command"
    );
    // SAFETY: an ioctl takes its argument struct as a raw pointer, so it has no safe form. The
    // pointer comes from the exclusive reference `arg`, so it is valid for reads and writes of
    // the size that the command encodes while the ioctl runs, and the caller vouches that `arg` is
    // the argument struct of `cmd` and for the pointers in it.
    unsafe { file.ioctl(cmd, ptr::from_mut(arg).cast()) }
}

/// # Panics
///
/// Panics if the kernel reports a page of no bytes, or of more than a `u64` counts.
#[must_use]
pub fn page_size() -> NonZeroU64 {
    let page = u64::try_from(rustix::param::page_size()).ok();
    page.and_then(NonZeroU64::new)
        .expect("the kernel reports a page of bytes that a u64 counts")
}

const HPAGE_PMD_SIZE_PATH: &str = "/sys/kernel/mm/transparent_hugepage/hpage_pmd_size";

#[must_use]
pub fn huge_page_size() -> Option<NonZeroU64> {
    let raw = fs::read_to_string(HPAGE_PMD_SIZE_PATH).ok()?;
    parse_huge_page_size(&raw)
}

fn parse_huge_page_size(raw: &str) -> Option<NonZeroU64> {
    raw.trim_ascii()
        .parse::<u64>()
        .ok()
        .and_then(NonZeroU64::new)
}

pub trait UserFenceWait: Send + Sync {
    fn arm(&self);

    fn disarm(&self);

    /// # Safety
    ///
    /// The `u64` that the wait compares must remain readable for as long as the wait runs.
    unsafe fn wait(&self, node: &dyn Node) -> WaitEnd;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitEnd {
    Met,
    Woken,
    Disarmed,
    QueueEnded(Errno),
    Failed(Errno),
}

pub trait HostVendorDriver: HostVendor + HostDriver {}

impl<T: HostVendor + HostDriver> HostVendorDriver for T {}

/// # Errors
///
/// Fails with [`UnservedDriver`] when `pick` gives none.
pub fn pick_vendor<V>(
    name: &[u8],
    pick: impl FnOnce(&[u8]) -> Option<V>,
) -> Result<V, UnservedDriver> {
    pick(name).ok_or_else(|| UnservedDriver {
        drm_name: name.to_vec(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnservedDriver {
    pub drm_name: Vec<u8>,
}

impl fmt::Display for UnservedDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = String::from_utf8_lossy(&self.drm_name);
        write!(f, "the vendors do not support the DRM driver {name:?}")
    }
}

impl Error for UnservedDriver {}

pub trait HostDriver {
    /// # Errors
    ///
    /// Fails with the error number of the driver.
    fn mmap_offset(&self, node: &dyn Node, handle: u32) -> Result<u64, Errno>;

    /// # Errors
    ///
    /// Fails with `EOPNOTSUPP` for a driver without such waits.
    fn user_fence_wait(
        &self,
        addr: u64,
        condition: Condition,
        queue: Option<u32>,
    ) -> Result<Arc<dyn UserFenceWait>, Errno>;

    fn counted_engine(&self, name: &str) -> CountedEngine;

    /// # Errors
    ///
    /// Fails with [`MemoryBindError`].
    fn memory_binder(&self, node: &Arc<dyn Node>)
    -> Result<Box<dyn MemoryBinder>, MemoryBindError>;

    /// # Errors
    ///
    /// Fails with `EOPNOTSUPP` for a driver without binds that signal their completion.
    fn bind_completion(&self, queue: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno>;

    /// # Errors
    ///
    /// Fails with the step of the opening that failed.
    fn copy_engine(&self, node: &Arc<dyn Node>)
    -> Result<Option<Box<dyn CopyEngine>>, CopyFailure>;

    fn sweep(&self, call: &mut SessionCall<'_>);

    /// The size of the shared memory region, which the vendor reads from the device with the calls
    /// of `query`.
    ///
    /// # Errors
    ///
    /// Fails with [`RegionSizeError`].
    fn shared_region_size(
        &self,
        query: &mut FileCall<'_>,
    ) -> Result<Option<NonZeroU64>, RegionSizeError>;

    /// Queries whether the host exec queue `handle` has been permanently banned.
    ///
    /// # Errors
    ///
    /// Fails with `EOPNOTSUPP` for a driver without per-queue sticky ban reporting, or with the
    /// error number of the driver ioctl.
    fn queue_banned(&self, node: &dyn Node, handle: u32) -> Result<bool, Errno>;

    /// The driver of the kernel that binds the GPUs to whose host files the character devices of
    /// the vendor belong, as the uevent of a GPU names it, or none for a vendor without character
    /// devices.
    fn character_driver(&self) -> Option<&'static str> {
        None
    }

    /// Verifies that the host driver release matches what this build expects.
    ///
    /// # Errors
    ///
    /// Fails with [`CharacterFileUnknown`] when the host driver release cannot be read or does not
    /// match.
    fn check_release(&self) -> Result<(), CharacterFileUnknown> {
        Ok(())
    }

    /// The host file of the character device `index` of the vendor, for the GPU of the render node
    /// `render`.
    ///
    /// # Errors
    ///
    /// Fails with [`CharacterFileUnknown`], by default with [`CharacterFileUnknown::NoDevice`] for a
    /// vendor without character devices.
    fn character_file(&self, index: u8, _render: &Path) -> Result<PathBuf, CharacterFileUnknown> {
        Err(CharacterFileUnknown::NoDevice(index))
    }

    /// The id by which the driver names the GPU of the render node `render` in the calls that name
    /// a GPU, or none for a driver whose calls name no GPU.
    ///
    /// # Errors
    ///
    /// Fails with the error number of the driver ioctl that tells the id.
    fn gpu(&self, _render: &dyn Node) -> Result<Option<u32>, Errno> {
        Ok(None)
    }
}

pub type SessionCall<'a> = dyn FnMut(u32, &[u8], &[u8]) -> Option<Called<Vec<u8>>> + 'a;

/// Calls an ioctl on a session of a host file of the device, as [`SessionCall`] on the session of
/// the render node does.
pub type FileCall<'a> = dyn FnMut(SessionFile, u32, &[u8], &[u8]) -> Option<Called<Vec<u8>>> + 'a;

/// The calls of `query` on the render node.
pub fn on_render<'a>(
    query: &'a mut FileCall<'_>,
) -> impl FnMut(u32, &[u8], &[u8]) -> Option<Called<Vec<u8>>> + 'a {
    |nr, args, segments| query(SessionFile::Render, nr, args, segments)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::parse_huge_page_size;

    #[test]
    fn parse_huge_page_size_reads_positive_integers_with_whitespace() {
        assert_eq!(
            parse_huge_page_size("  2097152\n"),
            NonZeroU64::new(2_097_152)
        );
    }

    #[test]
    fn parse_huge_page_size_rejects_empty_zero_and_malformed_values() {
        assert_eq!(parse_huge_page_size(""), None);
        assert_eq!(parse_huge_page_size("0\n"), None);
        assert_eq!(parse_huge_page_size("-4096\n"), None);
        assert_eq!(parse_huge_page_size("not-a-number\n"), None);
    }
}
