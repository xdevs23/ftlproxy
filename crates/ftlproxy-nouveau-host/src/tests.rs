// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::sync::{Arc, Mutex};

use ftlproxy_host_driver::{DeviceFile, Mapped, Node};
use ftlproxy_uapi::ioc_size;
use ftlproxy_wire::Errno;

mod guest_bind;
mod policy;
mod region;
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
        // SAFETY: the callers are the methods of `NouveauHost`, which pass the argument struct of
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

mod driver {
    use std::sync::Arc;

    use ftlproxy_core::driver::Condition;
    use ftlproxy_host_driver::bind::MemoryBindError;
    use ftlproxy_host_driver::{HostDriver, Node};
    use ftlproxy_log::CountedEngine;
    use ftlproxy_uapi_nouveau::{DRM_IOCTL_NOUVEAU_GEM_INFO, DrmNouveauGemInfo};
    use ftlproxy_wire::Errno;
    use ftlproxy_wire::session::Compare;
    use zerocopy::{FromBytes, IntoBytes};

    use super::{FakeNode, Issued};
    use crate::NouveauHost;

    #[test]
    fn the_mmap_offset_of_an_object_is_the_map_handle_that_gem_info_returns() {
        let node = FakeNode::new(|_, arg| {
            let info = DrmNouveauGemInfo::mut_from_bytes(arg).unwrap();
            info.map_handle = 0x1_0000_0000 + u64::from(info.handle);
            Ok(())
        });
        assert_eq!(NouveauHost.mmap_offset(&node, 7), Ok(0x1_0000_0007));
        let asked = DrmNouveauGemInfo {
            handle: 7,
            ..Default::default()
        };
        assert_eq!(
            node.issued(),
            [Issued {
                cmd: DRM_IOCTL_NOUVEAU_GEM_INFO,
                arg: asked.as_bytes().to_vec(),
            }]
        );
        let failing = FakeNode::new(|_, _| Err(Errno::ENOENT));
        assert_eq!(NouveauHost.mmap_offset(&failing, 7), Err(Errno::ENOENT));
    }

    #[test]
    fn nouveau_has_no_user_fences_completions_of_binds_bans_or_binds_of_memory() {
        let node: Arc<dyn Node> = Arc::new(FakeNode::new(|_, _| unreachable!("no ioctl")));
        let condition = Condition {
            value: 1,
            mask: u64::MAX,
            compare: Compare::Equal,
        };
        assert_eq!(
            NouveauHost.user_fence_wait(0x1000, condition, None).err(),
            Some(Errno::EOPNOTSUPP)
        );
        assert_eq!(
            NouveauHost.bind_completion(None).err(),
            Some(Errno::EOPNOTSUPP)
        );
        assert_eq!(NouveauHost.queue_banned(&*node, 3), Err(Errno::EOPNOTSUPP));
        assert_eq!(
            NouveauHost.memory_binder(&node).err(),
            Some(MemoryBindError::NoCoherentMapping)
        );
        assert!(matches!(NouveauHost.copy_engine(&node), Ok(None)));
    }

    #[test]
    fn nouveau_counts_no_engine_by_class() {
        assert_eq!(
            NouveauHost.counted_engine("gr"),
            CountedEngine::Unknown("gr".to_owned())
        );
    }
}
