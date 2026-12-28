// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Rust layouts of the ioctl header of nvidia-drm, and of the escapes of the resource manager of
//! nvidia-open, which its device files `nvidiactl` and `nvidia<minor>` take. Both come from the
//! headers of the nvidia-open release that [`rm::NV_VERSION_STRING`] names.

#![no_std]
#![forbid(unsafe_code)]

mod generated {
    ftlproxy_uapi::generated!("nvidia.rs");
    ftlproxy_uapi::generated!("nvidia_ioctls.rs");
}

pub mod escape;

/// The escapes of the resource manager, their parameters, the classes and controls that the escapes
/// name, and the parameters by which nvidia-drm imports a semaphore surface of the resource manager.
pub mod rm {
    ftlproxy_uapi::generated!("nvidia_rm.rs");
}

pub use generated::*;
