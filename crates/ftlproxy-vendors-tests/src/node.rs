// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::mem;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::slice;
use std::sync::{Arc, Mutex};

use ftlproxy_host_driver::{DeviceFile, Mapped, Node};
use ftlproxy_uapi::ioc_size;
use ftlproxy_wire::Errno;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Issued {
    pub(crate) cmd: u32,
    pub(crate) arg: Vec<u8>,
}

pub(crate) struct FailingNode {
    errno: Errno,
    issued: Mutex<Vec<Issued>>,
}

impl FailingNode {
    pub(crate) fn new(errno: Errno) -> FailingNode {
        FailingNode {
            errno,
            issued: Mutex::default(),
        }
    }

    pub(crate) fn issued(&self) -> Vec<Issued> {
        mem::take(&mut *self.issued.lock().unwrap())
    }
}

impl DeviceFile for FailingNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: the callers are the host halves of the vendors, which pass the argument struct
        // of `cmd`: a layout of the uAPI crate, which derives `IntoBytes` and so does not have
        // padding, and which lives until the ioctl returns. The stand-in does not have another way
        // to learn what the struct held, as the test cannot reach it.
        let arg = unsafe { slice::from_raw_parts(arg.cast::<u8>(), ioc_size(cmd)) };
        self.issued.lock().unwrap().push(Issued {
            cmd,
            arg: arg.to_vec(),
        });
        Err(self.errno)
    }
}

impl Node for FailingNode {
    fn map(&self, _: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
        Err(self.errno)
    }

    fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
        Err(self.errno)
    }

    fn handle_to_fd(&self, _: u32) -> Result<OwnedFd, Errno> {
        Err(self.errno)
    }

    fn fd_to_handle(&self, _: BorrowedFd<'_>) -> Result<u32, Errno> {
        Err(self.errno)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}
