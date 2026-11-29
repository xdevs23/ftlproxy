// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes, TryFromBytes};

use super::{ObjectId, QueueId, WatchId};
use crate::WireError;
use crate::frame::Payload;

/// A watch on a `u64` of an object, which fires once `(u64 & mask) compare (value & mask)` holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Watch {
    /// The id of the watch, which the executor chooses: no other watch of the session that is
    /// started and neither fired nor cancelled may have it.
    pub watch: WatchId,
    /// The object.
    pub object: ObjectId,
    /// The offset of the `u64` in the object, a multiple of [`Watch::VALUE_LEN`].
    pub offset: u64,
    /// The value to compare with.
    pub value: u64,
    /// The bits that the comparison uses.
    pub mask: u64,
    /// The comparison.
    pub compare: Compare,
    /// The queue whose work writes the `u64`, if any. A watch on a queue fails when the
    /// queue is reset.
    pub queue: Option<QueueId>,
}

/// A watch on a queue, which fails with `EIO` once the queue no longer runs work: the host
/// reset or banned it, or the session destroyed it. It does not end in any other way. The host
/// may give a queue that the session creates after a destroy the same id, which a running watch
/// may then follow, so a client cancels the watches of a queue that it destroys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueWatch {
    /// The id of the watch, under the rules of [`Watch::watch`].
    pub watch: WatchId,
    /// The queue.
    pub queue: QueueId,
}

/// How a [`Watch`] compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable)]
#[repr(u32)]
pub enum Compare {
    /// Equal.
    Equal = 0,
    /// Not equal.
    NotEqual = 1,
    /// Greater.
    Greater = 2,
    /// Greater or equal.
    GreaterOrEqual = 3,
    /// Less.
    Less = 4,
    /// Less or equal.
    LessOrEqual = 5,
}

impl Compare {
    /// Every comparison.
    pub const ALL: [Compare; 6] = [
        Compare::Equal,
        Compare::NotEqual,
        Compare::Greater,
        Compare::GreaterOrEqual,
        Compare::Less,
        Compare::LessOrEqual,
    ];
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct WatchBody {
    watch: u32,
    object: u32,
    offset: u64,
    value: u64,
    mask: u64,
    compare: u32,
    queue: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct QueueWatchBody {
    watch: u32,
    queue: u32,
}

impl Watch {
    /// The bytes of the `u64` that a watch compares.
    pub const VALUE_LEN: u64 = 8;

    /// Whether an object of `size` bytes has the `u64` of a watch at `offset`: all of its bytes,
    /// at a multiple of [`Watch::VALUE_LEN`].
    #[must_use]
    pub fn fits(offset: u64, size: u64) -> bool {
        offset.is_multiple_of(Watch::VALUE_LEN)
            && offset
                .checked_add(Watch::VALUE_LEN)
                .is_some_and(|end| end <= size)
    }

    pub(crate) fn body(&self) -> WatchBody {
        WatchBody {
            watch: self.watch.0,
            object: self.object.get(),
            offset: self.offset,
            value: self.value,
            mask: self.mask,
            compare: self.compare as u32,
            queue: QueueId::raw(self.queue),
        }
    }

    pub(crate) fn read(payload: &mut Payload<'_>) -> Result<Watch, WireError> {
        let body: WatchBody = payload.head()?;
        let compare = Compare::try_read_from_bytes(body.compare.as_bytes())
            .map_err(|_| WireError::Malformed)?;
        Ok(Watch {
            watch: WatchId(body.watch),
            object: ObjectId::read(body.object)?,
            offset: body.offset,
            value: body.value,
            mask: body.mask,
            compare,
            queue: QueueId::new(body.queue),
        })
    }
}

impl QueueWatch {
    pub(crate) fn body(self) -> QueueWatchBody {
        QueueWatchBody {
            watch: self.watch.0,
            queue: self.queue.get(),
        }
    }

    pub(crate) fn read(payload: &mut Payload<'_>) -> Result<QueueWatch, WireError> {
        let body: QueueWatchBody = payload.head()?;
        Ok(QueueWatch {
            watch: WatchId(body.watch),
            queue: QueueId::new(body.queue).ok_or(WireError::Malformed)?,
        })
    }
}

#[cfg(test)]
mod tests;
