// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::num::NonZeroU64;

use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::{ExportId, ExportIdBody, ObjectId, QueueId, TimelineId, TimelinePointBody, WatchId};
use crate::frame::{Payload, encode, len32, split};
use crate::message::{ErrnoBody, Kind, encode_object, failed, read_object, userspace_errno};
use crate::{Buffer, Called, Errno, OutOfMemory, RequestId, WireError};

/// The reply to a [`SessionRequest`] that ran.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionReply<B> {
    /// The result of a [`SessionRequest::Call`].
    Executed(Executed<B>),
    /// The bytes of a [`SessionRequest::Read`].
    Bytes(B),
    /// The changed bytes of a [`SessionRequest::ReadChanged`], as a list that [`push_change`]
    /// writes and [`Changes`] reads.
    Changes(B),
    /// The request ran and returns nothing.
    Done,
    /// The export of a [`SessionRequest::Export`].
    Exported(ExportId),
    /// The new object of a [`SessionRequest::Import`].
    Imported(ObjectId),
    /// The timeline created by a [`SessionRequest::ExportTimeline`].
    TimelineExported(TimelineId),
}

/// The result of a forwarded ioctl.
#[derive(Debug, PartialEq, Eq)]
pub struct Executed<B> {
    /// What the ioctl returned.
    pub called: Called<B>,
    /// The point that the work the call submitted signals when it completes, if it submitted
    /// work to a queue with a timeline.
    pub fence: Option<Fence>,
    /// The queue that was found banned when the call failed, if any.
    pub banned_queue: Option<QueueId>,
    /// The default bind queue created for a new VM with a timeline, if any.
    pub bind_queue: Option<QueueId>,
}

/// A point on the timeline of a queue. Points start at 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fence {
    /// The queue.
    pub queue: QueueId,
    /// The point.
    pub point: NonZeroU64,
}

/// A message from the host service on a session stream that is not a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    /// The work of every point of the timeline of `queue` up to `point` completed. The points of
    /// one queue only grow from event to event.
    FenceSignalled(Fence),
    /// The watch `watch` ended: its comparison held, or it failed with the error number.
    WatchFired {
        /// The watch.
        watch: WatchId,
        /// Whether the comparison held.
        result: Result<(), Errno>,
    },
    /// The session is lost, for the reason of the error number: the host reports nothing more
    /// of it, and every later request fails.
    Lost(Errno),
    /// A watched point on an exported timeline has been signalled.
    TimelineSignalled {
        /// The timeline.
        timeline: TimelineId,
        /// The point that signalled.
        point: u64,
    },
    /// The queue has been banned by the host driver and will not run further work.
    QueueBanned(QueueId),
}

/// A frame from the host service on a session stream.
#[derive(Debug, PartialEq, Eq)]
pub enum FromHost<B> {
    /// The reply to the request with this id, or the error number of a request that did not run.
    Reply(RequestId, Result<SessionReply<B>, Errno>),
    /// An event.
    Event(SessionEvent),
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct ExecutedBody {
    errno: u32,
    args_len: u32,
    queue: u32,
    banned_queue: u32,
    point: u64,
    bind_queue: u32,
    reserved: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct FenceBody {
    queue: u32,
    reserved: u32,
    point: u64,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct WatchFiredBody {
    watch: u32,
    errno: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct TimelineIdBody {
    timeline: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct QueueIdBody {
    queue: u32,
}

impl Fence {
    pub(crate) fn read(queue: u32, point: u64) -> Result<Fence, WireError> {
        match (QueueId::new(queue), NonZeroU64::new(point)) {
            (Some(queue), Some(point)) => Ok(Fence { queue, point }),
            _ => Err(WireError::Malformed),
        }
    }
}

impl<B: AsRef<[u8]>> Executed<B> {
    pub(crate) fn encode(
        &self,
        kind: Kind,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        let called = &self.called;
        let args = called.args.as_ref();
        let (errno, segments) = match &called.result {
            Ok(segments) => (0, segments.as_ref()),
            Err(errno) => (errno.get(), &[][..]),
        };
        let body = ExecutedBody {
            errno,
            args_len: len32(args.len())?,
            queue: QueueId::raw(self.fence.map(|fence| fence.queue)),
            banned_queue: QueueId::raw(self.banned_queue),
            point: self.fence.map_or(0, |fence| fence.point.get()),
            bind_queue: QueueId::raw(self.bind_queue),
            reserved: 0,
        };
        encode(out, kind, request, &[body.as_bytes(), args, segments])
    }
}

impl<'a> Executed<&'a mut [u8]> {
    pub(crate) fn read(payload: &mut Payload<'a>) -> Result<Self, WireError> {
        let body: ExecutedBody = payload.head()?;
        if body.reserved != 0 {
            return Err(WireError::Malformed);
        }
        let fence = match (body.queue, body.point) {
            (0, 0) => None,
            (queue, point) => Some(Fence::read(queue, point)?),
        };
        let banned_queue = QueueId::new(body.banned_queue);
        let bind_queue = QueueId::new(body.bind_queue);
        let args = payload.bytes(body.args_len as usize)?;
        let result = match body.errno {
            0 => Ok(payload.rest()),
            value => Err(userspace_errno(value)?),
        };
        Ok(Executed {
            called: Called { result, args },
            fence,
            banned_queue,
            bind_queue,
        })
    }

    #[cfg(any(test, feature = "alloc"))]
    #[must_use]
    pub fn into_owned(self) -> Executed<alloc::vec::Vec<u8>> {
        Executed {
            called: self.called.into_owned(),
            fence: self.fence,
            banned_queue: self.banned_queue,
            bind_queue: self.bind_queue,
        }
    }
}

pub(crate) const EXECUTED_HEAD_LEN: usize = size_of::<ExecutedBody>();

impl<B: AsRef<[u8]>> FromHost<B> {
    /// # Errors
    ///
    /// Fails without memory in `out`.
    pub fn encode(&self, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        let event = RequestId(0);
        match self {
            FromHost::Reply(request, Ok(reply)) => reply.encode(*request, out),
            FromHost::Reply(request, Err(errno)) => failed(*errno, *request, out),
            FromHost::Event(SessionEvent::FenceSignalled(fence)) => {
                let body = FenceBody {
                    queue: fence.queue.get(),
                    reserved: 0,
                    point: fence.point.get(),
                };
                encode(out, Kind::FenceSignalled, event, &[body.as_bytes()])
            }
            FromHost::Event(SessionEvent::WatchFired { watch, result }) => {
                let body = WatchFiredBody {
                    watch: watch.0,
                    errno: result.err().map_or(0, Errno::get),
                };
                encode(out, Kind::WatchFired, event, &[body.as_bytes()])
            }
            FromHost::Event(SessionEvent::Lost(errno)) => {
                let body = ErrnoBody { errno: errno.get() };
                encode(out, Kind::Lost, event, &[body.as_bytes()])
            }
            FromHost::Event(SessionEvent::TimelineSignalled { timeline, point }) => {
                TimelinePointBody::encode(*timeline, *point, Kind::TimelineSignalled, event, out)
            }
            FromHost::Event(SessionEvent::QueueBanned(queue)) => {
                let body = QueueIdBody { queue: queue.get() };
                encode(out, Kind::QueueBanned, event, &[body.as_bytes()])
            }
        }
    }
}

impl<B: AsRef<[u8]>> SessionReply<B> {
    fn encode(&self, request: RequestId, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        match self {
            SessionReply::Executed(executed) => executed.encode(Kind::Executed, request, out),
            SessionReply::Bytes(bytes) => encode(out, Kind::Bytes, request, &[bytes.as_ref()]),
            SessionReply::Changes(list) => encode(out, Kind::Changes, request, &[list.as_ref()]),
            SessionReply::Done => encode(out, Kind::Done, request, &[]),
            SessionReply::Exported(export) => {
                let body = ExportIdBody { export: export.0 };
                encode(out, Kind::Exported, request, &[body.as_bytes()])
            }
            SessionReply::Imported(object) => encode_object(*object, Kind::Imported, request, out),
            SessionReply::TimelineExported(timeline) => {
                let body = TimelineIdBody {
                    timeline: timeline.get(),
                };
                encode(out, Kind::TimelineExported, request, &[body.as_bytes()])
            }
        }
    }
}

impl<'a> FromHost<&'a mut [u8]> {
    /// # Errors
    ///
    /// Fails when the frame is not a message of this protocol.
    pub fn decode(frame: &'a mut [u8]) -> Result<Self, WireError> {
        let (header, mut payload) = split(frame)?;
        let request = RequestId(header.request);
        let reply = |reply| FromHost::Reply(request, Ok(reply));
        let message = match Kind::of(header.kind)? {
            Kind::Executed => reply(SessionReply::Executed(Executed::read(&mut payload)?)),
            Kind::Bytes => reply(SessionReply::Bytes(payload.rest())),
            Kind::Changes => reply(SessionReply::Changes(payload.rest())),
            Kind::Done => reply(SessionReply::Done),
            Kind::Exported => reply(SessionReply::Exported(ExportId(
                payload.head::<ExportIdBody>()?.export,
            ))),
            Kind::Imported => reply(SessionReply::Imported(read_object(&mut payload)?)),
            Kind::TimelineExported => reply(SessionReply::TimelineExported(TimelineId::read(
                payload.head::<TimelineIdBody>()?.timeline,
            )?)),
            Kind::Failed => FromHost::Reply(
                request,
                Err(userspace_errno(payload.head::<ErrnoBody>()?.errno)?),
            ),
            Kind::FenceSignalled => {
                let body: FenceBody = payload.head()?;
                if body.reserved != 0 {
                    return Err(WireError::Malformed);
                }
                let fence = Fence::read(body.queue, body.point)?;
                FromHost::Event(SessionEvent::FenceSignalled(fence))
            }
            Kind::WatchFired => {
                let body: WatchFiredBody = payload.head()?;
                let result = match body.errno {
                    0 => Ok(()),
                    value => Err(userspace_errno(value)?),
                };
                FromHost::Event(SessionEvent::WatchFired {
                    watch: WatchId(body.watch),
                    result,
                })
            }
            Kind::Lost => FromHost::Event(SessionEvent::Lost(userspace_errno(
                payload.head::<ErrnoBody>()?.errno,
            )?)),
            Kind::TimelineSignalled => {
                let (timeline, point) = TimelinePointBody::read(&mut payload)?;
                FromHost::Event(SessionEvent::TimelineSignalled { timeline, point })
            }
            Kind::QueueBanned => {
                let queue = QueueId::read(payload.head::<QueueIdBody>()?.queue)?;
                FromHost::Event(SessionEvent::QueueBanned(queue))
            }
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        if matches!(message, FromHost::Event(_)) && request != RequestId(0) {
            return Err(WireError::Malformed);
        }
        payload.end()?;
        Ok(message)
    }
}

#[cfg(any(test, feature = "alloc"))]
mod owned {
    use alloc::vec::Vec;

    use super::SessionReply;

    impl SessionReply<&mut [u8]> {
        #[must_use]
        pub fn into_owned(self) -> SessionReply<Vec<u8>> {
            match self {
                SessionReply::Executed(executed) => SessionReply::Executed(executed.into_owned()),
                SessionReply::Bytes(bytes) => SessionReply::Bytes(bytes.to_vec()),
                SessionReply::Changes(list) => SessionReply::Changes(list.to_vec()),
                SessionReply::Done => SessionReply::Done,
                SessionReply::Exported(export) => SessionReply::Exported(export),
                SessionReply::Imported(object) => SessionReply::Imported(object),
                SessionReply::TimelineExported(timeline) => {
                    SessionReply::TimelineExported(timeline)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
