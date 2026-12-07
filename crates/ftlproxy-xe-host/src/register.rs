// SPDX-License-Identifier: GPL-3.0-only

//! The registration of xe with `ftlproxy-vendors-host`, whose build registers each dependency that
//! has this module.

/// The registry of xe.
pub type Vendor = ftlproxy_xe::register::Vendor;

/// The host half of xe.
pub type Host = crate::XeHost;
