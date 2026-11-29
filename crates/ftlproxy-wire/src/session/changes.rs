// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::mem;

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use super::ObjectId;
use crate::frame::len32;
use crate::{Buffer, OutOfMemory, WireError};

/// The bytes of a block, in whole blocks of which a [`SessionRequest::ReadChanged`] reports
/// changes.
pub const CHANGE_BLOCK: usize = 64;

/// The bytes of the head of a change in a list, before the bytes of the change.
pub const CHANGE_HEAD_LEN: usize = size_of::<ChangeHead>();

#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
struct ChangeHead {
    offset: u64,
    len: u32,
    object: u32,
}

/// # Errors
///
/// Fails without memory in `list`.
pub fn push_change(
    list: &mut impl Buffer,
    object: ObjectId,
    offset: u64,
    len: u32,
) -> Result<&mut [u8], OutOfMemory> {
    let head = ChangeHead {
        offset,
        len,
        object: object.get(),
    };
    let change = list.grow(CHANGE_HEAD_LEN + len as usize)?;
    let (prefix, bytes) = change
        .split_at_mut_checked(CHANGE_HEAD_LEN)
        .ok_or(OutOfMemory)?;
    prefix.copy_from_slice(head.as_bytes());
    Ok(bytes)
}

#[cfg(any(test, feature = "alloc"))]
#[derive(Default)]
pub struct JoinedChanges {
    list: alloc::vec::Vec<u8>,
    last: Option<(ChangeHead, usize)>,
}

#[cfg(any(test, feature = "alloc"))]
impl JoinedChanges {
    /// # Errors
    ///
    /// Fails without memory in the list, which never aborts the process.
    pub fn push(
        &mut self,
        object: ObjectId,
        offset: u64,
        len: u32,
    ) -> Result<&mut [u8], OutOfMemory> {
        let follows = |head: &ChangeHead| {
            head.object == object.get()
                && head.offset.checked_add(u64::from(head.len)) == Some(offset)
        };
        let joined = self.last.as_ref().filter(|(head, _)| follows(head));
        if let Some((head, at)) = joined {
            let grown = ChangeHead {
                len: head.len.checked_add(len).ok_or(OutOfMemory)?,
                ..*head
            };
            let at = *at;
            self.list
                .try_reserve(len as usize)
                .map_err(|_| OutOfMemory)?;
            self.list[at..at + CHANGE_HEAD_LEN].copy_from_slice(grown.as_bytes());
            self.last = Some((grown, at));
            return self.list.grow(len as usize);
        }
        let more = CHANGE_HEAD_LEN + len as usize;
        self.list.try_reserve(more).map_err(|_| OutOfMemory)?;
        let head = ChangeHead {
            offset,
            len,
            object: object.get(),
        };
        self.last = Some((head, self.list.len()));
        push_change(&mut self.list, object, offset, len)
    }

    pub fn close_last(&mut self) {
        self.last = None;
    }

    #[must_use]
    pub fn into_list(self) -> alloc::vec::Vec<u8> {
        self.list
    }
}

/// The new bytes of an object from an offset on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change<'a> {
    /// The object.
    pub object: ObjectId,
    /// The offset of the first byte in the object.
    pub offset: u64,
    /// The bytes.
    pub bytes: &'a [u8],
}

/// A list of changes of objects of a session in the format of [`push_change`], in which every
/// change decodes: only a check of each change and [`ChangeList::push`] build one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangeList<B>(B);

impl<B: AsRef<[u8]>> ChangeList<B> {
    pub(crate) fn read(list: B) -> Result<ChangeList<B>, WireError> {
        Changes::new(list.as_ref()).try_for_each(|change| change.map(drop))?;
        Ok(ChangeList(list))
    }

    /// The changes, in order.
    pub fn iter(&self) -> impl Iterator<Item = Change<'_>> {
        Changes::new(self.0.as_ref()).map_while(Result::ok)
    }

    /// The list as a frame has it.
    pub fn bytes(&self) -> &[u8] {
        self.0.as_ref()
    }

    /// The number of bytes of the list as a frame has it.
    pub fn len(&self) -> usize {
        self.bytes().len()
    }

    /// Whether the list has no change.
    pub fn is_empty(&self) -> bool {
        self.bytes().is_empty()
    }

    /// The number of bytes of one more change that fit in the list within `limit` bytes in all,
    /// 0 if no byte does.
    pub fn room(&self, limit: usize) -> usize {
        limit.saturating_sub(self.len().saturating_add(CHANGE_HEAD_LEN))
    }

    /// The list, with its bytes borrowed.
    pub fn shared(&self) -> ChangeList<&[u8]> {
        ChangeList(self.0.as_ref())
    }
}

impl<B: Buffer + Default> ChangeList<B> {
    /// A list without changes.
    #[must_use]
    pub fn new() -> ChangeList<B> {
        ChangeList(B::default())
    }
}

impl<B: Buffer + Default> Default for ChangeList<B> {
    fn default() -> ChangeList<B> {
        ChangeList::new()
    }
}

impl<B: Buffer> ChangeList<B> {
    /// # Errors
    ///
    /// Fails without memory in the list, which never aborts the process.
    pub fn push(&mut self, object: ObjectId, offset: u64, bytes: &[u8]) -> Result<(), OutOfMemory> {
        push_change(&mut self.0, object, offset, len32(bytes.len())?)?.copy_from_slice(bytes);
        Ok(())
    }
}

#[cfg(any(test, feature = "alloc"))]
impl ChangeList<alloc::vec::Vec<u8>> {
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// The changes of a list, in order. The first change that does not decode ends the list.
pub struct Changes<'a>(&'a [u8]);

impl<'a> Changes<'a> {
    /// The changes of the list `list`.
    #[must_use]
    pub fn new(list: &'a [u8]) -> Changes<'a> {
        Changes(list)
    }
}

impl<'a> Iterator for Changes<'a> {
    type Item = Result<Change<'a>, WireError>;

    fn next(&mut self) -> Option<Self::Item> {
        let list = mem::take(&mut self.0);
        if list.is_empty() {
            return None;
        }
        let change = ChangeHead::read_from_prefix(list)
            .map_err(|_| WireError::Truncated)
            .and_then(|(head, rest)| {
                let object = ObjectId::read(head.object)?;
                let len = usize::try_from(head.len).map_err(|_| WireError::Truncated)?;
                let (bytes, rest) = rest.split_at_checked(len).ok_or(WireError::Truncated)?;
                self.0 = rest;
                Ok(Change {
                    object,
                    offset: head.offset,
                    bytes,
                })
            });
        Some(change)
    }
}

#[cfg(test)]
mod tests;
