// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::{CHANGE_BLOCK, CHANGE_HEAD_LEN, ObjectId};
use crate::frame::Payload;
use crate::{Buffer, OutOfMemory, WireError};

/// Bytes of an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    /// The object.
    pub object: ObjectId,
    /// The offset of the first byte in the object.
    pub offset: u64,
    /// The number of bytes.
    pub len: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(super) struct RangeBody {
    object: u32,
    len: u32,
    offset: u64,
}

impl Range {
    /// The most bytes that the changes of the range take in the reply to a
    /// [`SessionRequest::ReadChanged`]: every other block changed, each with the head of its
    /// change.
    #[must_use]
    pub fn changes_bound(&self) -> u64 {
        let first = self.offset % CHANGE_BLOCK as u64;
        let blocks = (first + u64::from(self.len)).div_ceil(CHANGE_BLOCK as u64);
        u64::from(self.len) + (blocks / 2 + 1) * CHANGE_HEAD_LEN as u64
    }

    pub(super) fn body(&self) -> RangeBody {
        RangeBody {
            object: self.object.get(),
            len: self.len,
            offset: self.offset,
        }
    }

    fn of(body: &RangeBody) -> Result<Range, WireError> {
        Ok(Range {
            object: ObjectId::read(body.object)?,
            offset: body.offset,
            len: body.len,
        })
    }

    pub(super) fn read(payload: &mut Payload<'_>) -> Result<Range, WireError> {
        Range::of(&payload.head()?)
    }
}

/// A list of ranges of objects of a session, each as a frame has it, in which every range decodes:
/// only a check of each range and [`RangeList::push`] build one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RangeList<B>(B);

impl<B: AsRef<[u8]>> RangeList<B> {
    pub(crate) fn read(list: B) -> Result<RangeList<B>, WireError> {
        let bytes = list.as_ref();
        if !bytes.len().is_multiple_of(size_of::<RangeBody>()) {
            return Err(WireError::Truncated);
        }
        ranges(bytes).try_for_each(|range| range.map(drop))?;
        Ok(RangeList(list))
    }

    /// The ranges, in order.
    pub fn iter(&self) -> impl Iterator<Item = Range> + '_ {
        ranges(self.0.as_ref()).map_while(Result::ok)
    }

    /// The list as a frame has it.
    pub fn bytes(&self) -> &[u8] {
        self.0.as_ref()
    }

    /// Whether the list has no range.
    pub fn is_empty(&self) -> bool {
        self.bytes().is_empty()
    }

    /// The list, with its bytes borrowed.
    pub fn shared(&self) -> RangeList<&[u8]> {
        RangeList(self.0.as_ref())
    }
}

fn ranges(list: &[u8]) -> impl Iterator<Item = Result<Range, WireError>> + '_ {
    let (bodies, _) = list.as_chunks::<{ size_of::<RangeBody>() }>();
    bodies.iter().map(|body| {
        let body: RangeBody = zerocopy::transmute!(*body);
        Range::of(&body)
    })
}

impl<B: Buffer + Default> RangeList<B> {
    /// A list without ranges.
    #[must_use]
    pub fn new() -> RangeList<B> {
        RangeList(B::default())
    }
}

impl<B: Buffer + Default> Default for RangeList<B> {
    fn default() -> RangeList<B> {
        RangeList::new()
    }
}

impl<B: Buffer> RangeList<B> {
    /// # Errors
    ///
    /// Fails without memory in the list.
    pub fn push(&mut self, range: Range) -> Result<(), OutOfMemory> {
        self.0.append(range.body().as_bytes())
    }
}

#[cfg(test)]
mod tests;
