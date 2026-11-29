// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Segment lists: the bytes behind the pointer fields of a call, one segment per pointer, in the
//! order of the walk.

use zerocopy::IntoBytes;

use crate::frame::{Payload, len32};
use crate::{Buffer, OutOfMemory, WireError};

const LEN_PREFIX: usize = size_of::<u32>();

/// # Errors
///
/// Fails without memory in `list`.
pub fn push(list: &mut impl Buffer, len: u32) -> Result<&mut [u8], OutOfMemory> {
    list.append(len.as_bytes())?;
    list.grow(len as usize)
}

/// # Errors
///
/// Fails without memory in `list`.
pub fn append(list: &mut impl Buffer, bytes: &[u8]) -> Result<(), OutOfMemory> {
    list.append(len32(bytes.len())?.as_bytes())?;
    list.append(bytes)
}

/// The bytes a segment of `len` bytes takes in a list.
#[must_use]
pub const fn encoded_len(len: u32) -> usize {
    LEN_PREFIX + len as usize
}

/// The segments of a list, in order, each mutable in place.
pub struct Segments<'a>(Payload<'a>);

impl<'a> Segments<'a> {
    /// The segments of the list `list`.
    pub fn new(list: &'a mut [u8]) -> Segments<'a> {
        Segments(Payload(list))
    }
}

impl<'a> Iterator for Segments<'a> {
    type Item = Result<&'a mut [u8], WireError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.0.is_empty() {
            return None;
        }
        Some(
            self.0
                .head::<u32>()
                .and_then(|len| self.0.bytes(len as usize)),
        )
    }
}

#[cfg(test)]
mod tests;
