// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The bound that a vendor must meet on the host.

use crate::character::FileRegistry;
use crate::policy::Policy;

/// What the host requires of the registry of a vendor.
///
/// The registry lists the ioctls of one host file of the driver and finds the registries of its
/// other files, and the policy contains the rules of the host for them. The host copies the vendor
/// into every session thread, so it is also `Copy`, `Send`, `Sync` and `'static`. Every type with
/// those traits is a `HostVendor`, so a vendor crate implements nothing for it.
pub trait HostVendor: FileRegistry + Policy + Copy + Send + Sync + 'static {}

impl<T: FileRegistry + Policy + Copy + Send + Sync + 'static> HostVendor for T {}
