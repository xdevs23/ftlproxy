// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The meaning of the xe uAPI: the walks of the argument structs, [`Xe`], the registry of the
//! ioctls that cross to the host, the registry of `DEVICE_QUERY` queries with the size and the
//! direction of their data, and the rewrites of query data as pure functions of the data and of
//! facts the caller passes in. The module [`guest`] implements
//! [`ftlproxy_core::driver::Driver`], with which the guest forwards the ioctls of a driver, for
//! [`Xe`].
//!
//! The walks follow the checks of the xe ioctls in Linux 7.2.9 and are stricter in one way: every
//! padding, reserved and extension field must be 0, also where xe reads none of it.

#![no_std]
#![forbid(unsafe_code)]

use ftlproxy_core::DrmName;
use ftlproxy_core::character::{CharacterDevice, CharacterDevices, NoCharacterDevices};
use ftlproxy_core::drm::GemClose;
use ftlproxy_core::walk::{Feature, Ioctl, Operation, Registry, Rule, Visitor, report_bits};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_DEVICE_QUERY, DRM_IOCTL_XE_EXEC, DRM_IOCTL_XE_EXEC_QUEUE_CREATE,
    DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY, DRM_IOCTL_XE_GEM_CREATE,
    DRM_IOCTL_XE_MADVISE, DRM_IOCTL_XE_VM_BIND, DRM_IOCTL_XE_VM_CREATE, DRM_IOCTL_XE_VM_DESTROY,
    DRM_IOCTL_XE_VM_GET_PROPERTY, DRM_IOCTL_XE_VM_QUERY_MEM_RANGE_ATTRS,
    DRM_XE_EXEC_QUEUE_SET_PROPERTY_MULTI_GROUP, DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE,
    DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE, DRM_XE_PXP_TYPE_HWDRM, DRM_XE_PXP_TYPE_NONE,
    DRM_XE_VM_BIND_OP_MAP_USERPTR, DrmXeExtSetProperty,
};
use ftlproxy_wire::Errno;

use nr::DEVICE_QUERY;

pub mod exec;
pub mod gem;
pub mod guest;
pub mod nr;
pub mod query;
pub mod register;
pub mod rewrite;
pub mod sync;
pub mod vm;
pub mod wait;

/// The name of the DRM driver of the host whose uAPI this crate describes, as
/// `DRM_IOCTL_VERSION` reports it. Mesa and Intel compute-runtime choose their backend by it.
pub const DRIVER_NAME: &str = "xe";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    UnknownQuery,
    QuerySize,
    UnknownFlag,
    UnknownValue,
    SyncHandle,
    UserFenceWait,
    TooManySyncs,
    LongRunningSignal,
    EmptyBindSync,
    ElementSize,
    FileDescriptor,
    ObjectSize,
    NoPlacement,
    UserFenceAlignment,
    TimelinePoint,
    BatchCount,
    UserMemoryObject,
    UserMemoryFlag,
}

impl Rule for Refusal {
    fn errno(&self) -> Errno {
        match self {
            Refusal::LongRunningSignal | Refusal::EmptyBindSync => Errno::EOPNOTSUPP,
            _ => Errno::EINVAL,
        }
    }
}

/// A use of the xe uAPI, which a walk reports for the policy of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// A flag of `GEM_CREATE`.
    GemCreateFlag(u32),
    /// A property that an extension of `GEM_CREATE` sets.
    GemCreateProperty(u32),
    /// A flag of `VM_CREATE`.
    VmCreateFlag(u32),
    /// An operation of `VM_BIND`.
    VmBindOperation(u32),
    /// A flag of a `VM_BIND` operation.
    VmBindFlag(u32),
    /// A flag of `EXEC_QUEUE_CREATE`.
    ExecQueueFlag(u32),
    /// A property that an extension of `EXEC_QUEUE_CREATE` sets.
    ExecQueueProperty(u32),
    /// An attribute type of `MADVISE`.
    MadviseAttribute(u32),
}

impl Feature for Use {
    fn maps_process_memory(&self) -> bool {
        matches!(self, Use::VmBindOperation(DRM_XE_VM_BIND_OP_MAP_USERPTR))
    }

    fn errno(&self) -> Errno {
        match self {
            // `xe_pxp_key_assign` in drivers/gpu/drm/xe/xe_pxp.c and `exec_queue_set_pxp_type` and
            // `exec_queue_set_multi_group` in drivers/gpu/drm/xe/xe_exec_queue.c of Linux 7.4-rc7
            // fail with ENODEV when PXP or multi-queue is unavailable, checked 2026-12-15.
            Use::GemCreateProperty(DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE)
            | Use::ExecQueueProperty(
                DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE
                | DRM_XE_EXEC_QUEUE_SET_PROPERTY_MULTI_GROUP,
            ) => Errno::ENODEV,
            _ => Errno::EINVAL,
        }
    }
}

/// The registry of the xe ioctls that cross to the host, and of `DRM_IOCTL_GEM_CLOSE` of the
/// DRM core for the objects that xe creates. An ioctl that it lacks fails with `EINVAL`, as an
/// unknown ioctl does in xe.
#[derive(Clone, Copy, Debug, Default)]
pub struct Xe;

impl DrmName for Xe {
    const DRM_NAME: &'static str = DRIVER_NAME;
}

impl CharacterDevices for Xe {
    type Registry = NoCharacterDevices;

    const CHARACTER_DEVICES: &'static [CharacterDevice<NoCharacterDevices>] = &[];
}

impl Registry for Xe {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        [
            Ioctl::new::<query::DeviceQuery, DRM_IOCTL_XE_DEVICE_QUERY>(),
            Ioctl::new::<gem::GemCreate, DRM_IOCTL_XE_GEM_CREATE>(),
            Ioctl::new::<GemClose, DRM_IOCTL_GEM_CLOSE>(),
            Ioctl::new::<vm::VmCreate, DRM_IOCTL_XE_VM_CREATE>(),
            Ioctl::new::<vm::VmDestroy, DRM_IOCTL_XE_VM_DESTROY>(),
            Ioctl::new::<vm::VmBind, DRM_IOCTL_XE_VM_BIND>(),
            Ioctl::new::<vm::VmGetProperty, DRM_IOCTL_XE_VM_GET_PROPERTY>(),
            Ioctl::new::<vm::VmQueryMemRangeAttrs, DRM_IOCTL_XE_VM_QUERY_MEM_RANGE_ATTRS>(),
            Ioctl::new::<vm::Madvise, DRM_IOCTL_XE_MADVISE>(),
            Ioctl::new::<exec::ExecQueueCreate, DRM_IOCTL_XE_EXEC_QUEUE_CREATE>(),
            Ioctl::new::<exec::ExecQueueDestroy, DRM_IOCTL_XE_EXEC_QUEUE_DESTROY>(),
            Ioctl::new::<exec::ExecQueueGetProperty, DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY>(),
            Ioctl::new::<exec::Exec, DRM_IOCTL_XE_EXEC>(),
        ]
        .into_iter()
        .find(|ioctl| ioctl.nr() == nr)
    }
}

/// The `DEVICE_QUERY` calls of query id `query`.
#[must_use]
pub const fn device_query(query: u32) -> Operation {
    Operation {
        nr: DEVICE_QUERY,
        selector: Some(query),
    }
}

fn flags<V: Visitor>(
    v: &mut V,
    field: &mut u32,
    known: u32,
    used: fn(u32) -> Use,
) -> Result<(), V::Error> {
    if *field & !known != 0 {
        return v.deny(&Refusal::UnknownFlag);
    }
    report_bits(v, *field, used)?;
    v.scalar(field)
}

fn set_property<V: Visitor>(
    s: &mut DrmXeExtSetProperty,
    v: &mut V,
    name: u32,
    last: u32,
    pxp_property: u32,
    used: fn(u32) -> Use,
) -> Result<(), V::Error> {
    if s.base.name != name || s.property > last {
        return v.deny(&Refusal::UnknownValue);
    }
    v.scalar(&mut s.base.name)?;
    v.reserved(&s.base.pad)?;
    v.scalar(&mut s.property)?;
    v.reserved(&s.pad)?;
    let [value] = &mut s.anon_1.bindgen_union_field;
    v.scalar(value)?;
    v.reserved(&s.reserved)?;
    let raw_value = *value;
    if s.property == pxp_property {
        // `gem_create_set_pxp_type` in drivers/gpu/drm/xe/xe_bo.c and `exec_queue_set_pxp_type` in
        // drivers/gpu/drm/xe/xe_exec_queue.c of Linux 7.4-rc7 accept `DRM_XE_PXP_TYPE_NONE` as a
        // no-op and fail any value other than `DRM_XE_PXP_TYPE_HWDRM` with EINVAL, checked
        // 2026-12-15.
        if raw_value == u64::from(DRM_XE_PXP_TYPE_HWDRM) {
            v.uses(used(s.property))?;
        } else if raw_value != u64::from(DRM_XE_PXP_TYPE_NONE) {
            return v.deny(&Refusal::UnknownValue);
        }
    } else {
        v.uses(used(s.property))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
