// SPDX-License-Identifier: GPL-3.0-only

//! The registration of amdgpu with `ftlproxy-vendors-host`, whose build registers each dependency
//! that has this module.

/// The registry of amdgpu.
pub type Vendor = ftlproxy_amdgpu::register::Vendor;

/// The host half of amdgpu.
pub type Host = crate::AmdgpuHost;
