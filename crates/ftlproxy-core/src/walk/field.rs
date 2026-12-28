// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::Visitor;

/// A field that visitors read and write as bytes.
pub trait Field: FromBytes + IntoBytes + Immutable {
    /// Whether every byte of the field is 0.
    fn is_zero(&self) -> bool {
        self.as_bytes().iter().all(|byte| *byte == 0)
    }
}

impl<T: FromBytes + IntoBytes + Immutable> Field for T {}

/// The fields of one struct, in the order every side visits them.
///
/// A walk hands a visitor only references into the struct it walks, never a copy of a field:
/// a visitor may find the offset of a field from its address.
///
/// A walk hands the visitor every field that holds an address through which the callee reads or
/// writes memory, through the visitor method for that kind of field. The host passes every other
/// field to the callee as the caller set it.
pub trait Walk {
    /// The struct.
    type Struct: Field;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn walk<V: Visitor>(s: &mut Self::Struct, v: &mut V) -> Result<(), V::Error>;

    /// The sub-operation that the struct selects, for an ioctl that has several, such as the
    /// query id of a query ioctl.
    #[must_use]
    fn selector(_: &Self::Struct) -> Option<u32> {
        None
    }
}

/// Which way the bytes behind a pointer travel, seen from the caller of the ioctl.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// The callee reads them.
    In,
    /// The callee writes them.
    Out,
    /// The callee reads them and writes them.
    InOut,
}

impl Dir {
    /// Whether the caller sends its bytes to the callee.
    #[must_use]
    pub const fn sends(self) -> bool {
        matches!(self, Dir::In | Dir::InOut)
    }

    /// Whether the bytes written by the callee are returned to the caller.
    #[must_use]
    pub const fn returns(self) -> bool {
        matches!(self, Dir::Out | Dir::InOut)
    }
}

/// The walk of a link of an extension chain.
pub trait Link: Walk {
    /// The number of links that a chain of this kind may have.
    const MAX_LINKS: usize;

    /// The pointer of `s` to the next link, 0 for the last one.
    fn next(s: &mut Self::Struct) -> &mut u64;
}
