// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The registration of amdgpu with `ftlproxy-vendors`, whose build registers each dependency that
//! has this module.

/// The registry of amdgpu.
pub type Vendor = crate::Amdgpu;
