// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::any::Any;
use core::fmt::Debug;

use ftlproxy_wire::Errno;

#[cfg(doc)]
use super::Visitor;

/// A use of the uAPI of a driver that a host may refuse, such as a flag or an operation. The crate
/// that implements the walks of a driver declares its uses as a type of its own, and a walk passes
/// every use a call makes to [`Visitor::uses`]. A use can cross threads, as the error of a denied
/// call that contains the use does.
pub trait Feature: Debug + Any + Send + Sync {
    /// The name of the type of the use, which a policy reports for a use of a type it does not
    /// know.
    fn type_name(&self) -> &'static str {
        core::any::type_name::<Self>()
    }

    /// Whether the use makes the device map memory of the process that issues the call, such as a
    /// bind of a user pointer, and not an object. A use does not map such memory unless the driver
    /// overrides this method.
    fn maps_process_memory(&self) -> bool {
        false
    }

    /// The error number with which a call fails when the host policy denies the use, matching the
    /// driver when the feature is unavailable or not permitted.
    fn errno(&self) -> Errno {
        Errno::EINVAL
    }
}

impl dyn Feature {
    /// The use as a value of its own type `F`, if that is its type.
    pub fn downcast<F: Feature>(&self) -> Option<&F> {
        (self as &dyn Any).downcast_ref()
    }
}
