// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Rust layouts of the Linux xe uAPI header.

#![no_std]
#![forbid(unsafe_code)]

mod generated {
    ftlproxy_uapi::generated!("xe.rs");
    ftlproxy_uapi::generated!("xe_ioctls.rs");
}

pub use generated::*;
