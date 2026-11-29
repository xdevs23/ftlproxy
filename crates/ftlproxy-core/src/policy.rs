// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The rules of the host for the calls that it forwards, which a vendor crate defines for its
//! driver.
//!
//! The executor that issues calls on the device checks each use that a walk reports with
//! [`Policy::check_use`], which returns a [`UseDenied`] for a use that the host does not allow, and
//! the executor rejects the call. The executor that wraps another executor runs the data that the
//! calls of an operation return through the [`HostRewrite`] that [`Policy::host_rewrite`] selects
//! for it, so that the capabilities that the host reports follow from the uses that it allows. A
//! vendor crate implements [`Policy`] on its registry.

use core::fmt;

use crate::rewrite::Malformed;
use crate::walk::{Feature, Operation};

/// Why the policy of the host does not allow a use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UseDenied {
    /// The host does not allow the use.
    Use,
    /// The use is of a type that the policy does not know, with the name of that type.
    ForeignUse(&'static str),
}

impl UseDenied {
    /// The sentence that shows why the policy did not allow the use `used`.
    #[must_use]
    pub fn describe(self, used: &dyn Feature) -> impl fmt::Display + '_ {
        Description { denied: self, used }
    }
}

struct Description<'a> {
    denied: UseDenied,
    used: &'a dyn Feature,
}

impl fmt::Display for Description<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.denied {
            UseDenied::Use => write!(f, "the use {:x?} is not allowed", self.used),
            UseDenied::ForeignUse(name) => write!(f, "a use of the unknown type {name}"),
        }
    }
}

/// What the host does with the data that the calls of an operation return, before the reply
/// leaves it.
#[derive(Clone, Copy, Debug)]
pub enum HostRewrite {
    /// Rewrites the data.
    Data(fn(&mut [u8]) -> Result<(), Malformed>),
    /// Fails the call with `ENODEV`, as the driver fails it on a device without the feature whose
    /// state the data reports.
    Unsupported,
}

/// The rules of the host for the calls that it forwards to the driver of a device.
pub trait Policy {
    /// # Errors
    ///
    /// Fails with [`UseDenied::Use`] for a use that the host does not allow, and with
    /// [`UseDenied::ForeignUse`] for a use of a type that the policy does not know.
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied>;

    /// The [`HostRewrite`] of the data that the calls of `operation` return, if there is one.
    #[must_use]
    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite>;
}
