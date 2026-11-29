// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::any::Any;
use core::fmt::Debug;

use ftlproxy_wire::Errno;

#[cfg(doc)]
use super::Visitor;

/// A rule of the uAPI of a driver that a call breaks. The crate that implements the walks of a
/// driver declares its rules as a type of its own, and a walk passes the rule a call breaks to
/// [`Visitor::deny`].
pub trait Rule: Debug + Any + Sync {
    /// The error number with which the driver fails a call that breaks the rule.
    fn errno(&self) -> Errno {
        Errno::EINVAL
    }
}

impl dyn Rule {
    /// The rule as a value of its own type `R`, if that is its type.
    pub fn downcast<R: Rule>(&self) -> Option<&R> {
        (self as &dyn Any).downcast_ref()
    }
}

/// The rule of every uAPI that the bytes of a length a callee reports take 32 bits at most.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LengthOverflow;

impl Rule for LengthOverflow {}
