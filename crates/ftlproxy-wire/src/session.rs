// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The messages of a session stream of the executor protocol, after its `OpenSession`.

mod changes;
mod id;
mod open;
mod range;
mod reply;
mod request;
mod watch;

#[cfg(any(test, feature = "alloc"))]
pub use changes::JoinedChanges;
pub use changes::{CHANGE_BLOCK, CHANGE_HEAD_LEN, Change, ChangeList, Changes, push_change};
pub use id::{ExportId, ObjectId, QueueId, SessionVm, TimelineId, VmId, WatchId};
pub(crate) use open::ClientBody;
pub use open::SessionOpen;
pub use range::{Range, RangeList};
pub(crate) use reply::EXECUTED_HEAD_LEN;
pub use reply::{Executed, Fence, FromHost, SessionEvent, SessionReply};
pub use request::SessionRequest;
pub(crate) use request::{ExportIdBody, TimelinePointBody};
pub use watch::{Compare, QueueWatch, Watch};
