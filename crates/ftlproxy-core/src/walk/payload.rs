// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use super::{Rule, Visitor, Walk};

/// The walk of an argument struct that a payload follows in a call to a caller-sized ioctl. The
/// host passes the payload to the callee as [`PayloadWalk::walk_payload`] leaves it, so
/// [`PayloadWalk::check_payload`] fails for every payload in which the callee reads an address or
/// an object handle: only the walk of a struct translates those.
pub trait PayloadWalk: Walk {
    /// # Errors
    ///
    /// Fails with the rule that `payload` breaks. The payload follows the argument struct `s`.
    fn check_payload(s: &Self::Struct, payload: &[u8]) -> Result<(), &'static dyn Rule>;

    /// Walks the fields of `payload` that the visitor checks, after the walk of the struct, by
    /// default none.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn walk_payload<V: Visitor>(payload: &mut [u8], v: &mut V) -> Result<(), V::Error> {
        v.payload(payload)
    }
}
