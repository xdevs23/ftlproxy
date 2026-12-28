// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::sync::{Arc, Mutex};

use ftlproxy_host_driver::{DeviceFile, Mapped, Node};
use ftlproxy_uapi::ioc_size;
use ftlproxy_wire::Errno;

mod driver;
mod policy;
mod sweep;

#[derive(Debug, PartialEq, Eq)]
struct Issued {
    cmd: u32,
    arg: Vec<u8>,
}

type Handler = Box<dyn FnMut(u32, &mut [u8]) -> Result<(), Errno> + Send>;

struct FakeNode {
    issued: Mutex<Vec<Issued>>,
    handler: Mutex<Handler>,
}

impl FakeNode {
    fn new(handler: impl FnMut(u32, &mut [u8]) -> Result<(), Errno> + Send + 'static) -> FakeNode {
        FakeNode {
            issued: Mutex::default(),
            handler: Mutex::new(Box::new(handler)),
        }
    }

    fn issued(&self) -> Vec<Issued> {
        std::mem::take(&mut *self.issued.lock().unwrap())
    }
}

impl DeviceFile for FakeNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: the callers are the methods of `NvidiaHost`, which pass the argument struct of
        // `cmd` through `ftlproxy_host_driver::call`: a layout of the uAPI crate of
        // `ioc_size(cmd)` bytes without padding, which lives until the ioctl returns.
        let bytes = unsafe { std::slice::from_raw_parts_mut(arg.cast::<u8>(), ioc_size(cmd)) };
        self.issued.lock().unwrap().push(Issued {
            cmd,
            arg: bytes.to_vec(),
        });
        (self.handler.lock().unwrap())(cmd, bytes)
    }
}

impl Node for FakeNode {
    fn map(&self, _: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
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
