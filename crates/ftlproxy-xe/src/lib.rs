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
use ftlproxy_core::drm::GemClose;
use ftlproxy_core::walk::{Feature, Ioctl, Operation, Registry, Rule, Visitor};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_DEVICE_QUERY, DRM_IOCTL_XE_EXEC, DRM_IOCTL_XE_EXEC_QUEUE_CREATE,
    DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY, DRM_IOCTL_XE_GEM_CREATE,
    DRM_IOCTL_XE_MADVISE, DRM_IOCTL_XE_VM_BIND, DRM_IOCTL_XE_VM_CREATE, DRM_IOCTL_XE_VM_DESTROY,
    DRM_IOCTL_XE_VM_GET_PROPERTY, DRM_IOCTL_XE_VM_QUERY_MEM_RANGE_ATTRS,
    DRM_XE_VM_BIND_OP_MAP_USERPTR, DrmXeExtSetProperty,
};
use ftlproxy_wire::Errno;

use nr::DEVICE_QUERY;

pub mod exec;
pub mod gem;
pub mod guest;
pub mod nr;
pub mod query;
pub mod rewrite;
pub mod sync;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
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
}

/// The registry of the xe ioctls that cross to the host, and of `DRM_IOCTL_GEM_CLOSE` of the
/// DRM core for the objects that xe creates. An ioctl that it lacks fails with `EINVAL`, as an
/// unknown ioctl does in xe.
#[derive(Clone, Copy, Debug, Default)]
pub struct Xe;

impl DrmName for Xe {
    const DRM_NAME: &'static str = DRIVER_NAME;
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
    let mut rest = *field;
    while rest != 0 {
        let flag = rest.isolate_lowest_one();
        v.uses(used(flag))?;
        rest &= !flag;
    }
    v.scalar(field)
}

fn set_property<V: Visitor>(
    s: &mut DrmXeExtSetProperty,
    v: &mut V,
    name: u32,
    last: u32,
    used: fn(u32) -> Use,
) -> Result<(), V::Error> {
    if s.base.name != name || s.property > last {
        return v.deny(&Refusal::UnknownValue);
    }
    v.scalar(&mut s.base.name)?;
    v.reserved(&s.base.pad)?;
    v.uses(used(s.property))?;
    v.scalar(&mut s.property)?;
    v.reserved(&s.pad)?;
    let [value] = &mut s.anon_1.bindgen_union_field;
    v.scalar(value)?;
    v.reserved(&s.reserved)
}

#[cfg(test)]
mod tests;
