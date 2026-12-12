// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Rust layouts of the Linux amdgpu uAPI header.

#![no_std]
#![forbid(unsafe_code)]

mod generated {
    ftlproxy_uapi::generated!("amdgpu.rs");
    ftlproxy_uapi::generated!("amdgpu_ioctls.rs");
}

pub use generated::*;
