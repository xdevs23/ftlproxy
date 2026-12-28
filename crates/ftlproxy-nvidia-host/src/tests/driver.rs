// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_core::driver::Condition;
use ftlproxy_host_driver::bind::MemoryBindError;
use ftlproxy_host_driver::{HostDriver, Node};
use ftlproxy_log::CountedEngine;
use ftlproxy_uapi_nvidia::{
    DRM_IOCTL_NVIDIA_GEM_MAP_OFFSET, DRM_IOCTL_NVIDIA_GET_DEV_INFO, DrmNvidiaGemMapOffsetParams,
    DrmNvidiaGetDevInfoParams,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::Compare;
use zerocopy::{FromBytes, IntoBytes};

use super::{FakeNode, Issued};
use crate::NvidiaHost;

#[test]
fn the_mmap_offset_of_an_object_is_the_offset_that_map_offset_returns() {
    let node = FakeNode::new(|_, arg| {
        let params = DrmNvidiaGemMapOffsetParams::mut_from_bytes(arg).unwrap();
        params.offset = 0x1_0000_0000 + u64::from(params.handle);
        Ok(())
    });
    assert_eq!(NvidiaHost.mmap_offset(&node, 7), Ok(0x1_0000_0007));
    let asked = DrmNvidiaGemMapOffsetParams {
        handle: 7,
        ..Default::default()
    };
    assert_eq!(
        node.issued(),
        [Issued {
            cmd: DRM_IOCTL_NVIDIA_GEM_MAP_OFFSET,
            arg: asked.as_bytes().to_vec(),
        }]
    );
    let failing = FakeNode::new(|_, _| Err(Errno::EINVAL));
    assert_eq!(NvidiaHost.mmap_offset(&failing, 7), Err(Errno::EINVAL));
}

#[test]
fn the_gpu_of_a_device_is_the_gpu_id_that_get_dev_info_returns() {
    let node = FakeNode::new(|_, arg| {
        DrmNvidiaGetDevInfoParams::mut_from_bytes(arg)
            .unwrap()
            .gpu_id = 0x100;
        Ok(())
    });
    assert_eq!(NvidiaHost.gpu(&node), Ok(Some(0x100)));
    assert_eq!(
        node.issued(),
        [Issued {
            cmd: DRM_IOCTL_NVIDIA_GET_DEV_INFO,
            arg: DrmNvidiaGetDevInfoParams::default().as_bytes().to_vec(),
        }]
    );
    let failing = FakeNode::new(|_, _| Err(Errno::ENODEV));
    assert_eq!(NvidiaHost.gpu(&failing), Err(Errno::ENODEV));
}

#[test]
fn nvidia_has_no_user_fences_bind_completions_bans_memory_binds_copy_engine_or_counted_engines() {
    let node: Arc<dyn Node> = Arc::new(FakeNode::new(|_, _| unreachable!("no ioctl")));
    let condition = Condition {
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
    };
    assert_eq!(
        NvidiaHost.user_fence_wait(0x1000, condition, None).err(),
        Some(Errno::EOPNOTSUPP)
    );
    assert_eq!(
        NvidiaHost.bind_completion(None).err(),
        Some(Errno::EOPNOTSUPP)
    );
    assert_eq!(NvidiaHost.queue_banned(&*node, 3), Err(Errno::EOPNOTSUPP));
    assert_eq!(
        NvidiaHost.memory_binder(&node).err(),
        Some(MemoryBindError::NoCoherentMapping)
    );
    assert!(matches!(NvidiaHost.copy_engine(&node), Ok(None)));
    assert_eq!(
        NvidiaHost.counted_engine("gr"),
        CountedEngine::Unknown("gr".to_owned())
    );
}
