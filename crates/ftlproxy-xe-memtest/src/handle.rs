// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;

use ftlproxy_uapi::drm::{
    DRM_IOCTL_GEM_CLOSE, DRM_IOCTL_SYNCOBJ_DESTROY, DrmGemClose, DrmSyncobjDestroy,
};
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, DRM_IOCTL_XE_VM_DESTROY, DrmXeExecQueueDestroy, DrmXeVmDestroy,
};

use crate::ioctl;
use crate::report::{Failed, Got, Step, StepKind, failed};

pub(crate) trait Destroy {
    const CMD: u32;
    const STEP: StepKind;

    fn of(id: u32) -> Self;
}

impl Destroy for DrmGemClose {
    const CMD: u32 = DRM_IOCTL_GEM_CLOSE;
    const STEP: StepKind = StepKind::GemClose;

    fn of(id: u32) -> DrmGemClose {
        DrmGemClose { handle: id, pad: 0 }
    }
}

impl Destroy for DrmSyncobjDestroy {
    const CMD: u32 = DRM_IOCTL_SYNCOBJ_DESTROY;
    const STEP: StepKind = StepKind::SyncobjDestroy;

    fn of(id: u32) -> DrmSyncobjDestroy {
        DrmSyncobjDestroy { handle: id, pad: 0 }
    }
}

impl Destroy for DrmXeExecQueueDestroy {
    const CMD: u32 = DRM_IOCTL_XE_EXEC_QUEUE_DESTROY;
    const STEP: StepKind = StepKind::QueueDestroy;

    fn of(id: u32) -> DrmXeExecQueueDestroy {
        DrmXeExecQueueDestroy {
            exec_queue_id: id,
            ..Default::default()
        }
    }
}

impl Destroy for DrmXeVmDestroy {
    const CMD: u32 = DRM_IOCTL_XE_VM_DESTROY;
    const STEP: StepKind = StepKind::VmDestroy;

    fn of(id: u32) -> DrmXeVmDestroy {
        DrmXeVmDestroy {
            vm_id: id,
            ..Default::default()
        }
    }
}

pub(crate) struct Handle<'file, D: Destroy> {
    file: &'file File,
    id: u32,
    kind: PhantomData<D>,
}

impl<'file, D: Destroy> Handle<'file, D> {
    pub(crate) fn new(file: &'file File, id: u32) -> Handle<'file, D> {
        Handle {
            file,
            id,
            kind: PhantomData,
        }
    }

    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    pub(crate) fn destroy(self, steps: &mut Vec<Step>) -> Result<(), Failed> {
        let handle = ManuallyDrop::new(self);
        ioctl(handle.file, D::CMD, &mut D::of(handle.id)).map_err(failed(D::STEP))?;
        steps.push(Step::new(D::STEP, Got::Nothing));
        Ok(())
    }
}

impl<D: Destroy> Drop for Handle<'_, D> {
    fn drop(&mut self) {
        let _closed_with_the_file_at_the_latest = ioctl(self.file, D::CMD, &mut D::of(self.id));
    }
}
