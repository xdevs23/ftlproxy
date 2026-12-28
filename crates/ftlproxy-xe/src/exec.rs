// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Exec queues and submissions: `EXEC_QUEUE_CREATE`, `EXEC_QUEUE_DESTROY`,
//! `EXEC_QUEUE_GET_PROPERTY` and `EXEC`, after `drivers/gpu/drm/xe/xe_exec_queue.c` and
//! `xe_exec.c` of Linux 7.2.9.

use core::num::TryFromIntError;

use ftlproxy_core::EngineClass;
use ftlproxy_core::walk::{
    Completion, Dir, DriverQueueState, Link, Name, SubmittedWork, SyncArray, Visitor, VmRef, Walk,
};
use ftlproxy_uapi_xe::{
    DRM_XE_ENGINE_CLASS_COMPUTE, DRM_XE_ENGINE_CLASS_COPY, DRM_XE_ENGINE_CLASS_RENDER,
    DRM_XE_ENGINE_CLASS_VIDEO_DECODE, DRM_XE_ENGINE_CLASS_VIDEO_ENHANCE,
    DRM_XE_ENGINE_CLASS_VM_BIND, DRM_XE_EXEC_QUEUE_EXTENSION_SET_PROPERTY,
    DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN, DRM_XE_EXEC_QUEUE_LOW_LATENCY_HINT,
    DRM_XE_EXEC_QUEUE_SET_DISABLE_STATE_CACHE_PERF_FIX, DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE,
    DRM_XE_MAX_SYNCS, DrmXeEngineClassInstance, DrmXeExec, DrmXeExecQueueCreate,
    DrmXeExecQueueDestroy, DrmXeExecQueueGetProperty, DrmXeExtSetProperty,
};
use ftlproxy_wire::Errno;

use crate::sync::Sync;
use crate::{Refusal, Use, flags, set_property};

// `xe_exec_queue_destroy_ioctl` and `xe_exec_queue_get_property_ioctl` in
// drivers/gpu/drm/xe/xe_exec_queue.c and `xe_exec_ioctl` in drivers/gpu/drm/xe/xe_exec.c of
// Linux 7.4-rc7 fail an unknown exec_queue_id with ENOENT, checked 2026-12-15.
const XE_QUEUE: Name = Name::Queue {
    unknown: Errno::ENOENT,
};
const CLOSED_XE_QUEUE: Name = Name::ClosedQueue {
    unknown: Errno::ENOENT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QueueWidth(u16);

impl From<QueueWidth> for DriverQueueState {
    fn from(width: QueueWidth) -> DriverQueueState {
        DriverQueueState::new(u32::from(width.0))
    }
}

impl TryFrom<DriverQueueState> for QueueWidth {
    type Error = TryFromIntError;

    fn try_from(state: DriverQueueState) -> Result<QueueWidth, TryFromIntError> {
        u16::try_from(state.get()).map(QueueWidth)
    }
}

pub(crate) struct ExecQueueCreate;

impl Walk for ExecQueueCreate {
    type Struct = DrmXeExecQueueCreate;

    fn walk<V: Visitor>(s: &mut DrmXeExecQueueCreate, v: &mut V) -> Result<(), V::Error> {
        v.chain::<ExecQueueExtension>(&mut s.extensions)?;
        v.scalar(&mut s.width)?;
        v.scalar(&mut s.num_placements)?;
        v.scalar(&mut s.vm_id)?;
        flags(
            v,
            &mut s.flags,
            DRM_XE_EXEC_QUEUE_LOW_LATENCY_HINT,
            Use::ExecQueueFlag,
        )?;
        let new = Name::NewQueue {
            vm: VmRef::Created(s.vm_id),
            unknown: Errno::ENOENT,
            state: QueueWidth(s.width).into(),
        };
        v.names(&mut s.exec_queue_id, new)?;
        let engines = u32::from(s.width).saturating_mul(u32::from(s.num_placements));
        v.array::<EngineInstance>(&mut s.instances, engines, Dir::In)?;
        v.reserved(&s.reserved)
    }
}

struct ExecQueueExtension;

impl Walk for ExecQueueExtension {
    type Struct = DrmXeExtSetProperty;

    fn walk<V: Visitor>(s: &mut DrmXeExtSetProperty, v: &mut V) -> Result<(), V::Error> {
        set_property(
            s,
            v,
            DRM_XE_EXEC_QUEUE_EXTENSION_SET_PROPERTY,
            DRM_XE_EXEC_QUEUE_SET_DISABLE_STATE_CACHE_PERF_FIX,
            DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE,
            Use::ExecQueueProperty,
        )
    }
}

impl Link for ExecQueueExtension {
    const MAX_LINKS: usize = 16;

    fn next(s: &mut DrmXeExtSetProperty) -> &mut u64 {
        &mut s.base.next_extension
    }
}

/// The class of engines that the uAPI numbers `class`.
#[must_use]
pub fn engine_class(class: u16) -> EngineClass {
    match u32::from(class) {
        DRM_XE_ENGINE_CLASS_RENDER => EngineClass::Render,
        DRM_XE_ENGINE_CLASS_COPY => EngineClass::Copy,
        DRM_XE_ENGINE_CLASS_VIDEO_DECODE => EngineClass::VideoDecode,
        DRM_XE_ENGINE_CLASS_VIDEO_ENHANCE => EngineClass::VideoEnhance,
        DRM_XE_ENGINE_CLASS_COMPUTE => EngineClass::Compute,
        DRM_XE_ENGINE_CLASS_VM_BIND => EngineClass::VmBind,
        _ => EngineClass::Unknown(class),
    }
}

struct EngineInstance;

impl Walk for EngineInstance {
    type Struct = DrmXeEngineClassInstance;

    fn walk<V: Visitor>(s: &mut DrmXeEngineClassInstance, v: &mut V) -> Result<(), V::Error> {
        v.placement(engine_class(s.engine_class))?;
        v.scalar(&mut s.engine_class)?;
        v.scalar(&mut s.engine_instance)?;
        v.scalar(&mut s.gt_id)?;
        v.reserved(&s.pad)
    }
}

pub(crate) struct ExecQueueDestroy;

impl Walk for ExecQueueDestroy {
    type Struct = DrmXeExecQueueDestroy;

    fn walk<V: Visitor>(s: &mut DrmXeExecQueueDestroy, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.exec_queue_id, CLOSED_XE_QUEUE)?;
        v.reserved(&s.pad)?;
        v.reserved(&s.reserved)
    }
}

pub(crate) struct ExecQueueGetProperty;

impl Walk for ExecQueueGetProperty {
    type Struct = DrmXeExecQueueGetProperty;

    fn walk<V: Visitor>(s: &mut DrmXeExecQueueGetProperty, v: &mut V) -> Result<(), V::Error> {
        v.must_be_zero(&s.extensions)?;
        v.names(&mut s.exec_queue_id, XE_QUEUE)?;
        if s.property != DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN {
            return v.deny(&Refusal::UnknownValue);
        }
        v.scalar(&mut s.property)?;
        v.scalar(&mut s.value)?;
        v.reserved(&s.reserved)
    }
}

pub(crate) struct Exec;

impl Walk for Exec {
    type Struct = DrmXeExec;

    fn walk<V: Visitor>(s: &mut DrmXeExec, v: &mut V) -> Result<(), V::Error> {
        v.must_be_zero(&s.extensions)?;
        let queue = v.queue(s.exec_queue_id, Errno::ENOENT)?;
        let batches = s.num_batch_buffer;
        if let Some(queue) = queue
            && batches != 0
            && QueueWidth::try_from(queue.state) != Ok(QueueWidth(batches))
        {
            return v.deny(&Refusal::BatchCount);
        }
        let completion = queue.map(|queue| queue.completion);
        let writes_user_fences = match (batches, completion) {
            (0, Some(completion)) => Some(completion == Completion::Syncobj),
            (0, None) => None,
            _ => Some(true),
        };
        let exec = SubmittedWork::Exec {
            queue: s.exec_queue_id,
            completion,
            writes_user_fences,
        };
        v.names(&mut s.exec_queue_id, XE_QUEUE)?;
        if s.num_syncs > DRM_XE_MAX_SYNCS {
            return v.deny(&Refusal::TooManySyncs);
        }
        v.syncs::<Sync>(
            SyncArray {
                ptr: &mut s.syncs,
                count: &mut s.num_syncs,
            },
            exec,
        )?;
        if s.num_batch_buffer > 1 {
            let len = u32::from(s.num_batch_buffer).saturating_mul(8);
            v.blob(&mut s.address, len, Dir::In)?;
        } else {
            v.scalar(&mut s.address)?;
        }
        v.scalar(&mut s.num_batch_buffer)?;
        v.reserved(&s.pad)?;
        v.reserved(&s.reserved)
    }
}

#[cfg(test)]
mod tests {
    use ftlproxy_core::walk::Feature;
    use ftlproxy_uapi_xe::{
        DRM_XE_EXEC_QUEUE_SET_PROPERTY_MULTI_GROUP, DRM_XE_PXP_TYPE_HWDRM, DRM_XE_PXP_TYPE_NONE,
        DrmXeUserExtension,
    };
    use ftlproxy_wire::Errno;

    use super::*;
    use crate::tests::{Seen, refuses, walked};

    #[test]
    fn exec_queue_pxp_and_multi_group_extensions_report_uses_and_errnos() {
        let ext = |property, value| {
            let mut ext = DrmXeExtSetProperty {
                base: DrmXeUserExtension {
                    name: DRM_XE_EXEC_QUEUE_EXTENSION_SET_PROPERTY,
                    ..Default::default()
                },
                property,
                ..Default::default()
            };
            ext.anon_1.bindgen_union_field = [value];
            ext
        };
        let none = walked::<ExecQueueExtension>(ext(
            DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE,
            u64::from(DRM_XE_PXP_TYPE_NONE),
        ));
        assert!(!none.iter().any(|seen| matches!(seen, Seen::Uses(_))));
        assert!(!none.iter().any(|seen| matches!(seen, Seen::Denied(_))));

        let hwdrm = walked::<ExecQueueExtension>(ext(
            DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE,
            u64::from(DRM_XE_PXP_TYPE_HWDRM),
        ));
        let pxp_use = Use::ExecQueueProperty(DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE);
        assert!(hwdrm.contains(&Seen::Uses(Some(pxp_use))));
        assert_eq!(pxp_use.errno(), Errno::ENODEV);

        assert!(refuses::<ExecQueueExtension>(
            ext(DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE, 99),
            Refusal::UnknownValue
        ));

        let multi =
            walked::<ExecQueueExtension>(ext(DRM_XE_EXEC_QUEUE_SET_PROPERTY_MULTI_GROUP, 1));
        let multi_use = Use::ExecQueueProperty(DRM_XE_EXEC_QUEUE_SET_PROPERTY_MULTI_GROUP);
        assert!(multi.contains(&Seen::Uses(Some(multi_use))));
        assert_eq!(multi_use.errno(), Errno::ENODEV);
    }
}
