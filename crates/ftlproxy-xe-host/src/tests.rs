// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::sync::{Arc, Mutex};

use ftlproxy_host_driver::bind::BindError;
use ftlproxy_host_driver::{DeviceFile, Mapped};
use ftlproxy_uapi::ioc_size;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY, DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
    DrmXeExecQueueGetProperty,
};
use ftlproxy_wire::session::SessionVm;
use zerocopy::{FromBytes, IntoBytes};

use crate::bind::created_vm;

use super::*;

type IoctlHandler = Box<dyn FnMut(u32, &mut [u8]) -> Result<(), Errno> + Send>;

struct FakeNode {
    issued: Mutex<Vec<(u32, Vec<u8>)>>,
    handler: Mutex<IoctlHandler>,
}

impl FakeNode {
    fn new(handler: impl FnMut(u32, &mut [u8]) -> Result<(), Errno> + Send + 'static) -> Self {
        FakeNode {
            issued: Mutex::new(Vec::new()),
            handler: Mutex::new(Box::new(handler)),
        }
    }

    fn issued(&self) -> Vec<(u32, Vec<u8>)> {
        self.issued.lock().unwrap().clone()
    }
}

impl DeviceFile for FakeNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: tests invoke this via `ftlproxy_host_driver::call` with valid struct buffers
        // matching `ioc_size(cmd)`.
        let bytes = unsafe { std::slice::from_raw_parts_mut(arg.cast::<u8>(), ioc_size(cmd)) };
        self.issued.lock().unwrap().push((cmd, bytes.to_vec()));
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

#[test]
fn the_busy_cycles_of_xe_name_each_engine_class_and_keep_any_other_name() {
    let class = |class| CountedEngine::Class(CountedClass::try_from(class).unwrap());
    for (name, engine) in [
        ("rcs", EngineClass::Render),
        ("bcs", EngineClass::Copy),
        ("vcs", EngineClass::VideoDecode),
        ("vecs", EngineClass::VideoEnhance),
        ("ccs", EngineClass::Compute),
    ] {
        assert_eq!(XeHost.counted_engine(name), class(engine), "{name}");
    }
    let other = CountedEngine::Unknown("other".to_owned());
    assert_eq!(XeHost.counted_engine("other"), other);
}

#[test]
fn a_bind_into_an_implicit_vm_of_the_file_is_refused_since_xe_files_have_none() {
    let created = ftlproxy_wire::session::VmId::new(7).unwrap();
    assert_eq!(created_vm(SessionVm::Created(created)), Ok(7));
    let refused = Err(BindError::Refused(Errno::EINVAL));
    assert_eq!(created_vm(SessionVm::OfFile), refused);
}

#[test]
fn queue_banned_queries_ban_property_through_host_driver() {
    for (value, expected) in [(0u64, false), (1, true), (u64::MAX, true)] {
        let node = FakeNode::new(move |cmd, bytes| {
            assert_eq!(cmd, DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY);
            let mut prop = DrmXeExecQueueGetProperty::read_from_bytes(bytes).unwrap();
            assert_eq!(prop.exec_queue_id, 7);
            assert_eq!(prop.property, DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN);
            prop.value = value;
            bytes.copy_from_slice(prop.as_bytes());
            Ok(())
        });
        assert_eq!(XeHost.queue_banned(&node, 7), Ok(expected));
        assert_eq!(node.issued().len(), 1);
    }

    let failing = FakeNode::new(|_, _| Err(Errno::ENOENT));
    assert_eq!(XeHost.queue_banned(&failing, 7), Err(Errno::ENOENT));
}
