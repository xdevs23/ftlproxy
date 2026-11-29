// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The numbers of the xe ioctls that the crates of xe name, as a call carries them.

use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_DEVICE_QUERY, DRM_IOCTL_XE_EXEC, DRM_IOCTL_XE_EXEC_QUEUE_CREATE,
    DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY, DRM_IOCTL_XE_GEM_CREATE,
    DRM_IOCTL_XE_GEM_MMAP_OFFSET, DRM_IOCTL_XE_VM_BIND, DRM_IOCTL_XE_VM_CREATE,
    DRM_IOCTL_XE_VM_DESTROY, DRM_IOCTL_XE_WAIT_USER_FENCE,
};

/// The number of `DEVICE_QUERY`.
pub const DEVICE_QUERY: u32 = ioc_nr(DRM_IOCTL_XE_DEVICE_QUERY);
/// The number of `GEM_CREATE`.
pub const GEM_CREATE: u32 = ioc_nr(DRM_IOCTL_XE_GEM_CREATE);
/// The number of `GEM_MMAP_OFFSET`.
pub const GEM_MMAP_OFFSET: u32 = ioc_nr(DRM_IOCTL_XE_GEM_MMAP_OFFSET);
/// The number of `VM_CREATE`.
pub const VM_CREATE: u32 = ioc_nr(DRM_IOCTL_XE_VM_CREATE);
/// The number of `VM_DESTROY`.
pub const VM_DESTROY: u32 = ioc_nr(DRM_IOCTL_XE_VM_DESTROY);
/// The number of `VM_BIND`.
pub const VM_BIND: u32 = ioc_nr(DRM_IOCTL_XE_VM_BIND);
/// The number of `EXEC_QUEUE_CREATE`.
pub const EXEC_QUEUE_CREATE: u32 = ioc_nr(DRM_IOCTL_XE_EXEC_QUEUE_CREATE);
/// The number of `EXEC_QUEUE_DESTROY`.
pub const EXEC_QUEUE_DESTROY: u32 = ioc_nr(DRM_IOCTL_XE_EXEC_QUEUE_DESTROY);
/// The number of `EXEC_QUEUE_GET_PROPERTY`.
pub const EXEC_QUEUE_GET_PROPERTY: u32 = ioc_nr(DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY);
/// The number of `EXEC`.
pub const EXEC: u32 = ioc_nr(DRM_IOCTL_XE_EXEC);
/// The number of `WAIT_USER_FENCE`.
pub const WAIT_USER_FENCE: u32 = ioc_nr(DRM_IOCTL_XE_WAIT_USER_FENCE);
