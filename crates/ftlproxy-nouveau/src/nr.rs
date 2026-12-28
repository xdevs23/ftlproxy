// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The numbers of the nouveau ioctls that the crates of nouveau name, as a call carries them.

use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nouveau::nvif::DRM_IOCTL_NOUVEAU_NVIF;
use ftlproxy_uapi_nouveau::{
    DRM_IOCTL_NOUVEAU_CHANNEL_ALLOC, DRM_IOCTL_NOUVEAU_CHANNEL_FREE, DRM_IOCTL_NOUVEAU_EXEC,
    DRM_IOCTL_NOUVEAU_GEM_CPU_FINI, DRM_IOCTL_NOUVEAU_GEM_CPU_PREP, DRM_IOCTL_NOUVEAU_GEM_INFO,
    DRM_IOCTL_NOUVEAU_GEM_NEW, DRM_IOCTL_NOUVEAU_GET_ZCULL_INFO, DRM_IOCTL_NOUVEAU_GETPARAM,
    DRM_IOCTL_NOUVEAU_VM_BIND, DRM_IOCTL_NOUVEAU_VM_INIT,
};

/// The number of `GETPARAM`.
pub const GETPARAM: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_GETPARAM);
/// The number of `CHANNEL_ALLOC`.
pub const CHANNEL_ALLOC: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_CHANNEL_ALLOC);
/// The number of `CHANNEL_FREE`.
pub const CHANNEL_FREE: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_CHANNEL_FREE);
/// The number of `NVIF`.
pub const NVIF: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_NVIF);
/// The number of `VM_INIT`.
pub const VM_INIT: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_VM_INIT);
/// The number of `VM_BIND`.
pub const VM_BIND: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_VM_BIND);
/// The number of `EXEC`.
pub const EXEC: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_EXEC);
/// The number of `GET_ZCULL_INFO`.
pub const GET_ZCULL_INFO: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_GET_ZCULL_INFO);
/// The number of `GEM_NEW`.
pub const GEM_NEW: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_GEM_NEW);
/// The number of `GEM_CPU_PREP`.
pub const GEM_CPU_PREP: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_GEM_CPU_PREP);
/// The number of `GEM_CPU_FINI`.
pub const GEM_CPU_FINI: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_GEM_CPU_FINI);
/// The number of `GEM_INFO`.
pub const GEM_INFO: u32 = ioc_nr(DRM_IOCTL_NOUVEAU_GEM_INFO);
