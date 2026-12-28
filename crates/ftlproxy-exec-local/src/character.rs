// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::path::Path;
use std::sync::Arc;

use ftlproxy_host_driver::device_file::ioctl;
use ftlproxy_host_driver::{DeviceFile, Mapped, Node};
use ftlproxy_wire::Errno;

use crate::node::WakeSignal;
use crate::open_node;

/// A file of a character device of the vendor, whose ioctls are its only use: it has no objects to
/// map or share, and no DRM file to reopen.
pub(crate) struct CharacterFile {
    file: Arc<File>,
    wake: WakeSignal,
}

impl CharacterFile {
    pub(crate) fn open(path: &Path, wake: WakeSignal) -> io::Result<CharacterFile> {
        Ok(CharacterFile {
            file: Arc::new(File::from(open_node(path)?)),
            wake,
        })
    }

    pub(crate) fn file(&self) -> &Arc<File> {
        &self.file
    }
}

impl DeviceFile for CharacterFile {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: the caller vouches for the argument.
        unsafe { ioctl(self.file.as_fd(), cmd, arg) }
    }
}

impl Node for CharacterFile {
    fn map(&self, _: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn interrupt(&self, thread: RawPthread) -> Result<(), Errno> {
        self.wake.interrupt(thread)
    }

    fn handle_to_fd(&self, _: u32) -> Result<OwnedFd, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn fd_to_handle(&self, _: BorrowedFd<'_>) -> Result<u32, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}
