// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The ioctl numbers of amdgpu, extracted from the command constants of `ftlproxy-uapi-amdgpu`.

use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_amdgpu::{
    DRM_IOCTL_AMDGPU_BO_LIST, DRM_IOCTL_AMDGPU_CS, DRM_IOCTL_AMDGPU_CTX,
    DRM_IOCTL_AMDGPU_GEM_CREATE, DRM_IOCTL_AMDGPU_GEM_METADATA, DRM_IOCTL_AMDGPU_GEM_MMAP,
    DRM_IOCTL_AMDGPU_GEM_OP, DRM_IOCTL_AMDGPU_GEM_VA, DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE,
    DRM_IOCTL_AMDGPU_INFO, DRM_IOCTL_AMDGPU_VM, DRM_IOCTL_AMDGPU_WAIT_CS,
    DRM_IOCTL_AMDGPU_WAIT_FENCES,
};

/// The ioctl number of `DRM_IOCTL_AMDGPU_GEM_CREATE`.
pub const GEM_CREATE: u32 = ioc_nr(DRM_IOCTL_AMDGPU_GEM_CREATE);
/// The ioctl number of `DRM_IOCTL_AMDGPU_GEM_MMAP`.
pub const GEM_MMAP: u32 = ioc_nr(DRM_IOCTL_AMDGPU_GEM_MMAP);
/// The ioctl number of `DRM_IOCTL_AMDGPU_CTX`.
pub const CTX: u32 = ioc_nr(DRM_IOCTL_AMDGPU_CTX);
/// The ioctl number of `DRM_IOCTL_AMDGPU_BO_LIST`.
pub const BO_LIST: u32 = ioc_nr(DRM_IOCTL_AMDGPU_BO_LIST);
/// The ioctl number of `DRM_IOCTL_AMDGPU_CS`.
pub const CS: u32 = ioc_nr(DRM_IOCTL_AMDGPU_CS);
/// The ioctl number of `DRM_IOCTL_AMDGPU_INFO`.
pub const INFO: u32 = ioc_nr(DRM_IOCTL_AMDGPU_INFO);
/// The ioctl number of `DRM_IOCTL_AMDGPU_GEM_METADATA`.
pub const GEM_METADATA: u32 = ioc_nr(DRM_IOCTL_AMDGPU_GEM_METADATA);
/// The ioctl number of `DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE`.
pub const GEM_WAIT_IDLE: u32 = ioc_nr(DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE);
/// The ioctl number of `DRM_IOCTL_AMDGPU_GEM_VA`.
pub const GEM_VA: u32 = ioc_nr(DRM_IOCTL_AMDGPU_GEM_VA);
/// The ioctl number of `DRM_IOCTL_AMDGPU_WAIT_CS`.
pub const WAIT_CS: u32 = ioc_nr(DRM_IOCTL_AMDGPU_WAIT_CS);
/// The ioctl number of `DRM_IOCTL_AMDGPU_GEM_OP`.
pub const GEM_OP: u32 = ioc_nr(DRM_IOCTL_AMDGPU_GEM_OP);
/// The ioctl number of `DRM_IOCTL_AMDGPU_WAIT_FENCES`.
pub const WAIT_FENCES: u32 = ioc_nr(DRM_IOCTL_AMDGPU_WAIT_FENCES);
/// The ioctl number of `DRM_IOCTL_AMDGPU_VM`.
pub const VM: u32 = ioc_nr(DRM_IOCTL_AMDGPU_VM);
