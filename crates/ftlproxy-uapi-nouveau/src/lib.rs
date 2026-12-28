// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Rust layouts of the Linux nouveau uAPI header, and of the structs of the `NVIF` ioctl of
//! nouveau, which Linux installs no header for.

#![no_std]
#![forbid(unsafe_code)]

mod generated {
    ftlproxy_uapi::generated!("nouveau.rs");
    ftlproxy_uapi::generated!("nouveau_ioctls.rs");
}

pub mod nvif;

pub use generated::*;

/// Every nouveau ioctl, indexed by `nr - DRM_COMMAND_BASE`: [`NOUVEAU_IOCTLS`] and `NVIF`, whose
/// command the header does not define.
pub const NOUVEAU_COMMANDS: [Option<ftlproxy_uapi::Ioctl>; NOUVEAU_IOCTLS.len()] =
    ftlproxy_uapi::with_ioctl(
        NOUVEAU_IOCTLS,
        ftlproxy_uapi::Ioctl::new(nvif::DRM_IOCTL_NOUVEAU_NVIF, c"NOUVEAU_NVIF"),
    );
