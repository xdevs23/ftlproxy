// SPDX-License-Identifier: GPL-3.0-only

//! The registration of nouveau with `ftlproxy-vendors-host`, whose build registers each dependency
//! that has this module.

/// The registry of nouveau.
pub type Vendor = ftlproxy_nouveau::register::Vendor;

/// The host half of nouveau.
pub type Host = crate::NouveauHost;
