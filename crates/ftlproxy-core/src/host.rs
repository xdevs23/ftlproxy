// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The bound that a vendor must meet on the host.

use crate::policy::Policy;
use crate::walk::Registry;

/// What the host requires of the registry of a vendor.
///
/// The registry lists the ioctls of the driver and the policy contains the rules of the host for
/// them. The host copies the vendor into every session thread, so it is also `Copy`, `Send`,
/// `Sync` and `'static`. Every type with those traits is a `HostVendor`, so a vendor crate
/// implements nothing for it.
pub trait HostVendor: Registry + Policy + Copy + Send + Sync + 'static {}

impl<T: Registry + Policy + Copy + Send + Sync + 'static> HostVendor for T {}
