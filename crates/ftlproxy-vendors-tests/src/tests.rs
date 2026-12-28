// SPDX-License-Identifier: GPL-3.0-only

use std::slice;
use std::sync::Arc;

use ftlproxy_amdgpu::DRIVER_NAME as AMDGPU_DRIVER_NAME;
use ftlproxy_host_driver::bind::{BindError, MemoryBindError};
use ftlproxy_host_driver::copy::CopyFailure;
use ftlproxy_host_driver::{HostDriver, Node};
use ftlproxy_nouveau::DRIVER_NAME as NOUVEAU_DRIVER_NAME;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_INFO_HW_IP_INFO, AMDGPU_VA_OP_CLEAR, DRM_IOCTL_AMDGPU_GEM_MMAP, DRM_IOCTL_AMDGPU_GEM_VA,
    DRM_IOCTL_AMDGPU_INFO, DrmAmdgpuGemMmap, DrmAmdgpuGemMmapIn, DrmAmdgpuGemVa, DrmAmdgpuInfo,
};
use ftlproxy_uapi_nouveau::{DRM_IOCTL_NOUVEAU_GEM_INFO, DrmNouveauGemInfo};
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_DEVICE_QUERY, DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY, DRM_IOCTL_XE_GEM_MMAP_OFFSET,
    DRM_IOCTL_XE_VM_BIND, DRM_XE_DEVICE_QUERY_GT_LIST, DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
    DrmXeDeviceQuery, DrmXeExecQueueGetProperty, DrmXeGemMmapOffset, DrmXeVmBind,
};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{SessionVm, VmId};
use ftlproxy_xe::DRIVER_NAME;
use zerocopy::{FromBytes, IntoBytes};

use crate::node::{FailingNode, Issued};

const FAILURE: Errno = Errno::EIO;

fn xe_vendor() -> Vendor {
    Vendor::from_drm_name(DRIVER_NAME.as_bytes()).unwrap()
}

fn amdgpu_vendor() -> Vendor {
    Vendor::from_drm_name(AMDGPU_DRIVER_NAME.as_bytes()).unwrap()
}

fn gt_list_query() -> Issued {
    let query = DrmXeDeviceQuery {
        query: DRM_XE_DEVICE_QUERY_GT_LIST,
        ..Default::default()
    };
    Issued {
        cmd: DRM_IOCTL_XE_DEVICE_QUERY,
        arg: query.as_bytes().to_vec(),
    }
}

#[test]
fn the_host_driver_passes_the_handle_of_an_object_to_its_vendor_for_its_mmap_offset() {
    let node = FailingNode::new(FAILURE);
    let offset = xe_vendor().mmap_offset(&node, 7);
    assert_eq!(offset, Err(FAILURE));
    let asked = DrmXeGemMmapOffset {
        handle: 7,
        ..Default::default()
    };
    let expected = Issued {
        cmd: DRM_IOCTL_XE_GEM_MMAP_OFFSET,
        arg: asked.as_bytes().to_vec(),
    };
    assert_eq!(node.issued(), [expected]);
}

#[test]
fn the_host_driver_passes_the_node_to_its_vendor_for_a_binder_of_memory() {
    let node = Arc::new(FailingNode::new(FAILURE));
    let shared: Arc<dyn Node> = node.clone();
    let mut binder = xe_vendor().memory_binder(&shared).unwrap();
    assert_eq!(node.issued(), [], "opening the binder issues no ioctl");
    let vm = SessionVm::Created(VmId::new(5).unwrap());
    let bound = binder.bind(vm, &[]);
    assert_eq!(bound, Err(MemoryBindError::DeviceQuery(FAILURE)));
    assert_eq!(node.issued(), [gt_list_query()]);
}

#[test]
fn the_binder_passes_an_unbind_to_its_vendor() {
    let node = Arc::new(FailingNode::new(FAILURE));
    let shared: Arc<dyn Node> = node.clone();
    let mut binder = xe_vendor().memory_binder(&shared).unwrap();
    let vm = SessionVm::Created(VmId::new(5).unwrap());
    let unbound = binder.unbind(vm, &[0x1000..0x3000, 0x8000..0x9000]);
    assert_eq!(unbound, Err(BindError::Refused(FAILURE)));
    let [issued]: [Issued; 1] = node.issued().try_into().unwrap();
    assert_eq!(issued.cmd, DRM_IOCTL_XE_VM_BIND);
    let bind = DrmXeVmBind::read_from_bytes(&issued.arg).unwrap();
    assert_eq!((bind.vm_id, bind.num_binds), (5, 2));
}

#[test]
fn an_unbind_from_an_implicit_vm_of_the_file_is_refused_without_an_ioctl_on_xe() {
    let node = Arc::new(FailingNode::new(FAILURE));
    let shared: Arc<dyn Node> = node.clone();
    let mut binder = xe_vendor().memory_binder(&shared).unwrap();
    let span = 0x1000..0x3000;
    let unbound = binder.unbind(SessionVm::OfFile, slice::from_ref(&span));
    assert_eq!(unbound, Err(BindError::Refused(Errno::EINVAL)));
    assert_eq!(node.issued(), []);
}

#[test]
fn the_host_driver_passes_the_node_to_its_vendor_for_a_copy_engine() {
    let node = Arc::new(FailingNode::new(FAILURE));
    let shared: Arc<dyn Node> = node.clone();
    let engine = xe_vendor().copy_engine(&shared);
    let failed = CopyFailure {
        step: "query",
        errno: Some(FAILURE),
    };
    assert_eq!(engine.err(), Some(failed));
    assert_eq!(node.issued(), [gt_list_query()]);
}

#[test]
fn the_host_driver_routes_amdgpu_mmap_offset_and_memory_binder() {
    let node = FailingNode::new(FAILURE);
    assert_eq!(amdgpu_vendor().mmap_offset(&node, 11), Err(FAILURE));
    let mut asked = DrmAmdgpuGemMmap::default();
    let input: &mut DrmAmdgpuGemMmapIn = zerocopy::transmute_mut!(&mut asked);
    *input = DrmAmdgpuGemMmapIn { handle: 11, pad: 0 };
    assert_eq!(
        node.issued(),
        [Issued {
            cmd: DRM_IOCTL_AMDGPU_GEM_MMAP,
            arg: asked.as_bytes().to_vec(),
        }]
    );

    let node = Arc::new(FailingNode::new(FAILURE));
    let shared: Arc<dyn Node> = node.clone();
    assert_eq!(
        amdgpu_vendor().copy_engine(&shared).err(),
        Some(CopyFailure {
            step: "query",
            errno: Some(FAILURE),
        })
    );
    let [issued]: [Issued; 1] = node.issued().try_into().unwrap();
    assert_eq!(issued.cmd, DRM_IOCTL_AMDGPU_INFO);
    let info = DrmAmdgpuInfo::read_from_bytes(&issued.arg).unwrap();
    assert_eq!(info.query, AMDGPU_INFO_HW_IP_INFO);
    let mut binder = amdgpu_vendor().memory_binder(&shared).unwrap();
    let span = 0x1000..0x3000;
    assert_eq!(
        binder.unbind(
            SessionVm::Created(VmId::new(1).unwrap()),
            slice::from_ref(&span)
        ),
        Err(BindError::Refused(Errno::EINVAL))
    );
    assert_eq!(node.issued(), []);

    assert_eq!(
        binder.unbind(SessionVm::OfFile, slice::from_ref(&span)),
        Err(BindError::Refused(FAILURE))
    );
    let [issued]: [Issued; 1] = node.issued().try_into().unwrap();
    assert_eq!(issued.cmd, DRM_IOCTL_AMDGPU_GEM_VA);
    let va = DrmAmdgpuGemVa::read_from_bytes(&issued.arg).unwrap();
    assert_eq!(
        (va.operation, va.va_address, va.map_size),
        (AMDGPU_VA_OP_CLEAR, 0x1000, 0x2000)
    );
}

#[test]
fn the_host_driver_passes_queue_banned_to_its_vendor() {
    let node = FailingNode::new(FAILURE);
    assert_eq!(xe_vendor().queue_banned(&node, 7), Err(FAILURE));
    let asked = DrmXeExecQueueGetProperty {
        exec_queue_id: 7,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        ..Default::default()
    };
    assert_eq!(
        node.issued(),
        [Issued {
            cmd: DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY,
            arg: asked.as_bytes().to_vec(),
        }]
    );

    assert_eq!(
        amdgpu_vendor().queue_banned(&node, 7),
        Err(Errno::EOPNOTSUPP)
    );
    assert_eq!(node.issued(), []);
}

#[test]
fn the_host_driver_routes_nouveau_mmap_offset_and_has_no_binder_of_memory() {
    let nouveau = Vendor::from_drm_name(NOUVEAU_DRIVER_NAME.as_bytes()).unwrap();
    let node = Arc::new(FailingNode::new(FAILURE));
    assert_eq!(nouveau.mmap_offset(&*node, 11), Err(FAILURE));
    let asked = DrmNouveauGemInfo {
        handle: 11,
        ..Default::default()
    };
    assert_eq!(
        node.issued(),
        [Issued {
            cmd: DRM_IOCTL_NOUVEAU_GEM_INFO,
            arg: asked.as_bytes().to_vec(),
        }]
    );

    let shared: Arc<dyn Node> = node.clone();
    assert_eq!(
        nouveau.memory_binder(&shared).err(),
        Some(MemoryBindError::NoCoherentMapping)
    );
    assert!(matches!(nouveau.copy_engine(&shared), Ok(None)));
    assert_eq!(nouveau.queue_banned(&*node, 7), Err(Errno::EOPNOTSUPP));
    assert_eq!(node.issued(), []);
}
