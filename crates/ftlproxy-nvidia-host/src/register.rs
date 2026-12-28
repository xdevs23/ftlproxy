// SPDX-License-Identifier: GPL-3.0-only

//! The registration of nvidia-open with `ftlproxy-vendors-host`, whose build registers each
//! dependency that has this module.

/// The registry of nvidia-open.
pub type Vendor = ftlproxy_nvidia::register::Vendor;

/// The host half of nvidia-open.
pub type Host = crate::NvidiaHost;
