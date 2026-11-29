// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_host_driver::unknown_device::UnknownDevice;
use ftlproxy_host_driver::{Node, call};
use ftlproxy_uapi::drm::{
    DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_DESTROY, DrmSyncobjCreate, DrmSyncobjDestroy,
};
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_EXEC_QUEUE_CREATE, DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, DRM_IOCTL_XE_VM_CREATE,
    DRM_IOCTL_XE_VM_DESTROY, DRM_XE_DEVICE_QUERY_ENGINES, DRM_XE_DEVICE_QUERY_GT_LIST,
    DRM_XE_ENGINE_CLASS_COPY, DrmXeEngineClassInstance, DrmXeExecQueueCreate,
    DrmXeExecQueueDestroy, DrmXeVmCreate, DrmXeVmDestroy,
};

use super::CopyError;
use crate::query::{self, device_query};
use crate::quirk::MemCopyFacts;

pub(super) struct MainCopyEngine {
    pub(super) instance: DrmXeEngineClassInstance,
    pub(super) pat_index: u16,
    pub(super) mem_copy: MemCopyFacts,
}

pub(super) fn copy_engine(node: &dyn Node) -> Result<Option<MainCopyEngine>, CopyError> {
    let gts = device_query(node, DRM_XE_DEVICE_QUERY_GT_LIST).map_err(CopyError::Query)?;
    let (main, platform) = match query::main_platform(&gts) {
        Ok(main) => main,
        Err(UnknownDevice::ReplyMalformed) => return Err(CopyError::MalformedQuery),
        Err(UnknownDevice::GenerationUnreported | UnknownDevice::GenerationUnlisted(_)) => {
            return Ok(None);
        }
    };
    let Some(mem_copy) = platform.mem_copy else {
        return Ok(None);
    };
    let engines = device_query(node, DRM_XE_DEVICE_QUERY_ENGINES).map_err(CopyError::Query)?;
    let copy = const { narrow(DRM_XE_ENGINE_CLASS_COPY) };
    let mut engines = query::engines(&engines).map_err(|_| CopyError::MalformedQuery)?;
    let engine = engines.find(|engine| engine.engine_class == copy && engine.gt_id == main.gt_id);
    Ok(engine.map(|instance| MainCopyEngine {
        instance,
        pat_index: platform.coherent_pat,
        mem_copy,
    }))
}

pub(super) struct CopyVm {
    pub(super) node: Arc<dyn Node>,
    pub(super) id: u32,
}

impl CopyVm {
    pub(super) fn new(node: &Arc<dyn Node>) -> Result<CopyVm, CopyError> {
        let mut create = DrmXeVmCreate::default();
        // SAFETY: the ioctl is the only way to create a VM, and the struct is the one of the
        // command. xe fails a call with an extension (`xe_vm_create_ioctl` in `xe_vm.c` of Linux
        // 7.2.9), and the rest are flags and the id that it returns, so the kernel follows no
        // pointer.
        unsafe { call(&**node, DRM_IOCTL_XE_VM_CREATE, &mut create) }
            .map_err(CopyError::CreateVm)?;
        Ok(CopyVm {
            node: node.clone(),
            id: create.vm_id,
        })
    }
}

impl Drop for CopyVm {
    fn drop(&mut self) {
        let mut destroy = DrmXeVmDestroy {
            vm_id: self.id,
            ..Default::default()
        };
        // SAFETY: the ioctl is the only way to destroy a VM, and the struct is the one of the
        // command: an id, padding and reserved fields, so the kernel follows no pointer.
        let _gone = unsafe { call(&*self.node, DRM_IOCTL_XE_VM_DESTROY, &mut destroy) };
    }
}

pub(super) struct ExecQueue {
    node: Arc<dyn Node>,
    pub(super) id: u32,
}

impl ExecQueue {
    pub(super) fn new(
        node: &Arc<dyn Node>,
        vm: &CopyVm,
        instance: DrmXeEngineClassInstance,
    ) -> Result<ExecQueue, CopyError> {
        let mut create = DrmXeExecQueueCreate {
            width: 1,
            num_placements: 1,
            vm_id: vm.id,
            instances: (&raw const instance).addr() as u64,
            ..Default::default()
        };
        // SAFETY: the ioctl is the only way to create an exec queue, and the struct is the one of
        // the command. It has no extension, and points to the one engine of its width and its
        // placements, which lives until the ioctl returns.
        unsafe { call(&**node, DRM_IOCTL_XE_EXEC_QUEUE_CREATE, &mut create) }
            .map_err(CopyError::CreateQueue)?;
        Ok(ExecQueue {
            node: node.clone(),
            id: create.exec_queue_id,
        })
    }
}

impl Drop for ExecQueue {
    fn drop(&mut self) {
        let mut destroy = DrmXeExecQueueDestroy {
            exec_queue_id: self.id,
            ..Default::default()
        };
        // SAFETY: as for a VM, with the struct of the command that destroys a queue.
        let _gone = unsafe { call(&*self.node, DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, &mut destroy) };
    }
}

pub(super) struct Timeline {
    node: Arc<dyn Node>,
    pub(super) handle: u32,
}

impl Timeline {
    pub(super) fn new(node: &Arc<dyn Node>) -> Result<Timeline, CopyError> {
        let mut create = DrmSyncobjCreate::default();
        // SAFETY: the ioctl is the only way to create a syncobj, and the struct is the one of the
        // command: the handle that it returns and the flags, so the kernel follows no pointer.
        unsafe { call(&**node, DRM_IOCTL_SYNCOBJ_CREATE, &mut create) }
            .map_err(CopyError::CreateTimeline)?;
        Ok(Timeline {
            node: node.clone(),
            handle: create.handle,
        })
    }
}

impl Drop for Timeline {
    fn drop(&mut self) {
        let mut destroy = DrmSyncobjDestroy {
            handle: self.handle,
            pad: 0,
        };
        // SAFETY: the ioctl is the only way to destroy a syncobj, and the struct is the one of the
        // command: the handle and the padding, so the kernel follows no pointer.
        let _gone = unsafe { call(&*self.node, DRM_IOCTL_SYNCOBJ_DESTROY, &mut destroy) };
    }
}
