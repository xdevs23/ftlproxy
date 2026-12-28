// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::{
    ChangeList, ExportId, Fence, ObjectId, QueueWatch, Range, RangeList, SessionVm, TimelineId,
    Watch, WatchId,
};
use crate::frame::{Payload, encode, len32, split};
use crate::message::{Kind, encode_object, read_object};
use crate::{Buffer, OutOfMemory, RequestId, WireError};

/// A request on a session stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionRequest<B> {
    /// Runs one ioctl of the session, whose names are those of the executor, as the module
    /// describes.
    /// The reply is a [`SessionReply::Executed`].
    Call {
        /// The ioctl number.
        nr: u32,
        /// The argument struct, with every pointer field 0.
        args: B,
        /// The bytes behind the pointers that are sent.
        segments: B,
        /// The largest returning segment list, in bytes, that fits the caller's reply room.
        max_return_segments: u32,
    },
    /// Reads the bytes of `range`. The reply is [`SessionReply::Bytes`] with exactly them.
    Read(Range),
    /// Writes each change of the list to its object at its offset. The reply is
    /// [`SessionReply::Done`]. A change that does not lie within its object, or that overlaps
    /// another change of the list, fails the request before any byte is written.
    Write(ChangeList<B>),
    /// Reads the bytes of each range of the list that differ from what the executor last wrote or
    /// got of them. The reply is [`SessionReply::Changes`]: the changes of the ranges in the order
    /// of the ranges, those of one range in the order of their offsets. Each change lies within
    /// its range and covers whole blocks of [`CHANGE_BLOCK`] bytes from a multiple of it in the
    /// object, up to the end of the range, and two changes of a range have at least one unchanged
    /// block between them. A range that does not lie within its object, or that overlaps another
    /// range of the list, fails the request before any byte is compared. For this request, an
    /// object starts out with every byte 0, and plain [`SessionRequest::Read`]s do not count.
    ReadChanged(RangeList<B>),
    /// Starts a watch. The reply is [`SessionReply::Done`], and a [`SessionEvent::WatchFired`]
    /// follows once the watch ends. An id of a watch that runs fails with `EBUSY`.
    Watch(Watch),
    /// Starts a watch of a queue. The reply is [`SessionReply::Done`], and a
    /// [`SessionEvent::WatchFired`] follows once the watch ends. A queue that no longer runs work
    /// fails the request with `EIO`, and an id of a watch that runs fails it with `EBUSY`.
    WatchQueue(QueueWatch),
    /// Starts a watch of the host file of the session, which ends once a read of the file finds
    /// data, as a poll of the file reports it, and ends with `EIO` once the poll reports an error
    /// or a hang-up. The reply is [`SessionReply::Done`], and a [`SessionEvent::WatchFired`]
    /// follows once the watch ends. An id of a watch that runs fails the request with `EBUSY`, as
    /// does a watch of the file while another one runs.
    WatchFile(WatchId),
    /// Cancels the watch `watch` if it runs. The reply is [`SessionReply::Done`], after which no
    /// [`SessionEvent::WatchFired`] of that watch comes: a watch that fired before has sent its
    /// event before the reply.
    CancelWatch {
        /// The watch.
        watch: WatchId,
    },
    /// Exports the object for the sessions of the executor. The reply is
    /// [`SessionReply::Exported`] with the id of the export, which holds the host object until the
    /// executor releases it, also after this session ends. A driver that cannot export the object
    /// fails the request with its error number.
    Export(ObjectId),
    /// Gives the session an object of its own for the host object of an export. The reply is
    /// [`SessionReply::Imported`] with the new object. An export that does not exist fails the
    /// request with `ENOENT`, and one whose host object the session has already with `EEXIST`.
    Import(ExportId),
    /// Creates an exportable syncobj timeline owned by the session. The reply is
    /// [`SessionReply::TimelineExported`] with the new timeline id.
    ExportTimeline,
    /// Signals `point` on `timeline`, optionally waiting for `after` on a queue of the session.
    /// The reply is [`SessionReply::Done`].
    SignalTimeline {
        /// The timeline to signal.
        timeline: TimelineId,
        /// The point to signal.
        point: u64,
        /// Optional queue fence to wait for before signalling.
        after: Option<Fence>,
    },
    /// Watches `point` on `timeline`. The reply is [`SessionReply::Done`], and a
    /// [`SessionEvent::TimelineSignalled`] follows once the point signals.
    WatchTimeline {
        /// The timeline to watch.
        timeline: TimelineId,
        /// The point to watch.
        point: u64,
    },
    /// Returns the default bind queue of a VM in which submitted work signals syncobjs. When a bind
    /// into the VM does not set a bind queue, the bind signals completion on the timeline of this
    /// queue, and before the first request it fails with `EINVAL`. The executor creates the queue
    /// at the first request for the VM and returns the same queue for every later request. The
    /// reply is [`SessionReply::DefaultBindQueue`]. The request fails with `ENOENT` for a VM that
    /// the session does not have, and with `EINVAL` for a VM in which submitted work does not
    /// signal syncobjs.
    DefaultBindQueue(SessionVm),
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct CallBody {
    nr: u32,
    args_len: u32,
    max_return_segments: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct WatchIdBody {
    watch: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct ExportIdBody {
    pub(crate) export: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct VmBody {
    vm: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SignalTimelineBody {
    timeline: u32,
    after_queue: u32,
    point: u64,
    after_point: u64,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct TimelinePointBody {
    pub(crate) timeline: u32,
    pub(crate) reserved: u32,
    pub(crate) point: u64,
}

impl TimelinePointBody {
    pub(crate) fn encode(
        timeline: TimelineId,
        point: u64,
        kind: Kind,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        let body = TimelinePointBody {
            timeline: timeline.get(),
            reserved: 0,
            point,
        };
        encode(out, kind, request, &[body.as_bytes()])
    }

    pub(crate) fn read(payload: &mut Payload<'_>) -> Result<(TimelineId, u64), WireError> {
        let body: TimelinePointBody = payload.head()?;
        if body.reserved != 0 {
            return Err(WireError::Malformed);
        }
        Ok((TimelineId::read(body.timeline)?, body.point))
    }
}

impl<B: AsRef<[u8]>> SessionRequest<B> {
    /// The request, with its byte parts borrowed.
    pub fn shared(&self) -> SessionRequest<&[u8]> {
        match self {
            SessionRequest::Call {
                nr,
                args,
                segments,
                max_return_segments,
            } => SessionRequest::Call {
                nr: *nr,
                args: args.as_ref(),
                segments: segments.as_ref(),
                max_return_segments: *max_return_segments,
            },
            SessionRequest::Read(range) => SessionRequest::Read(*range),
            SessionRequest::Write(changes) => SessionRequest::Write(changes.shared()),
            SessionRequest::ReadChanged(ranges) => SessionRequest::ReadChanged(ranges.shared()),
            SessionRequest::Watch(watch) => SessionRequest::Watch(*watch),
            SessionRequest::WatchQueue(watch) => SessionRequest::WatchQueue(*watch),
            SessionRequest::WatchFile(watch) => SessionRequest::WatchFile(*watch),
            SessionRequest::CancelWatch { watch } => SessionRequest::CancelWatch { watch: *watch },
            SessionRequest::Export(object) => SessionRequest::Export(*object),
            SessionRequest::Import(export) => SessionRequest::Import(*export),
            SessionRequest::ExportTimeline => SessionRequest::ExportTimeline,
            SessionRequest::SignalTimeline {
                timeline,
                point,
                after,
            } => SessionRequest::SignalTimeline {
                timeline: *timeline,
                point: *point,
                after: *after,
            },
            SessionRequest::WatchTimeline { timeline, point } => SessionRequest::WatchTimeline {
                timeline: *timeline,
                point: *point,
            },
            SessionRequest::DefaultBindQueue(vm) => SessionRequest::DefaultBindQueue(*vm),
        }
    }

    /// # Errors
    ///
    /// Fails without memory in `out`.
    pub fn encode(&self, request: RequestId, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        match self {
            SessionRequest::Call {
                nr,
                args,
                segments,
                max_return_segments,
            } => {
                let (args, segments) = (args.as_ref(), segments.as_ref());
                let body = CallBody {
                    nr: *nr,
                    args_len: len32(args.len())?,
                    max_return_segments: *max_return_segments,
                };
                encode(
                    out,
                    Kind::ExecCall,
                    request,
                    &[body.as_bytes(), args, segments],
                )
            }
            SessionRequest::Read(range) => {
                encode(out, Kind::Read, request, &[range.body().as_bytes()])
            }
            SessionRequest::Write(changes) => encode(out, Kind::Write, request, &[changes.bytes()]),
            SessionRequest::ReadChanged(ranges) => {
                encode(out, Kind::ReadChanged, request, &[ranges.bytes()])
            }
            SessionRequest::Watch(watch) => {
                encode(out, Kind::Watch, request, &[watch.body().as_bytes()])
            }
            SessionRequest::WatchQueue(watch) => {
                encode(out, Kind::WatchQueue, request, &[watch.body().as_bytes()])
            }
            SessionRequest::WatchFile(watch) => {
                let body = WatchIdBody { watch: watch.0 };
                encode(out, Kind::WatchFile, request, &[body.as_bytes()])
            }
            SessionRequest::CancelWatch { watch } => {
                let body = WatchIdBody { watch: watch.0 };
                encode(out, Kind::CancelWatch, request, &[body.as_bytes()])
            }
            SessionRequest::Export(object) => encode_object(*object, Kind::Export, request, out),
            SessionRequest::Import(export) => {
                let body = ExportIdBody { export: export.0 };
                encode(out, Kind::Import, request, &[body.as_bytes()])
            }
            SessionRequest::ExportTimeline => encode(out, Kind::ExportTimeline, request, &[]),
            SessionRequest::SignalTimeline {
                timeline,
                point,
                after,
            } => {
                let (after_queue, after_point) = match *after {
                    Some(fence) => (fence.queue.get(), fence.point.get()),
                    None => (0, 0),
                };
                let body = SignalTimelineBody {
                    timeline: timeline.get(),
                    after_queue,
                    point: *point,
                    after_point,
                };
                encode(out, Kind::SignalTimeline, request, &[body.as_bytes()])
            }
            SessionRequest::WatchTimeline { timeline, point } => {
                TimelinePointBody::encode(*timeline, *point, Kind::WatchTimeline, request, out)
            }
            SessionRequest::DefaultBindQueue(vm) => {
                let body = VmBody { vm: vm.raw() };
                encode(out, Kind::DefaultBindQueue, request, &[body.as_bytes()])
            }
        }
    }
}

impl<'a> SessionRequest<&'a mut [u8]> {
    /// # Errors
    ///
    /// Fails when the frame is not a request of this protocol.
    pub fn decode(frame: &'a mut [u8]) -> Result<(RequestId, Self), WireError> {
        let (header, mut payload) = split(frame)?;
        let request = match Kind::of(header.kind)? {
            Kind::ExecCall => {
                let body: CallBody = payload.head()?;
                SessionRequest::Call {
                    nr: body.nr,
                    args: payload.bytes(body.args_len as usize)?,
                    segments: payload.rest(),
                    max_return_segments: body.max_return_segments,
                }
            }
            Kind::Read => SessionRequest::Read(Range::read(&mut payload)?),
            Kind::Write => SessionRequest::Write(ChangeList::read(payload.rest())?),
            Kind::ReadChanged => SessionRequest::ReadChanged(RangeList::read(payload.rest())?),
            Kind::Watch => SessionRequest::Watch(Watch::read(&mut payload)?),
            Kind::WatchQueue => SessionRequest::WatchQueue(QueueWatch::read(&mut payload)?),
            Kind::WatchFile => {
                SessionRequest::WatchFile(WatchId(payload.head::<WatchIdBody>()?.watch))
            }
            Kind::CancelWatch => SessionRequest::CancelWatch {
                watch: WatchId(payload.head::<WatchIdBody>()?.watch),
            },
            Kind::Export => SessionRequest::Export(read_object(&mut payload)?),
            Kind::Import => {
                SessionRequest::Import(ExportId(payload.head::<ExportIdBody>()?.export))
            }
            Kind::ExportTimeline => SessionRequest::ExportTimeline,
            Kind::SignalTimeline => {
                let body: SignalTimelineBody = payload.head()?;
                let timeline = TimelineId::read(body.timeline)?;
                let after = match (body.after_queue, body.after_point) {
                    (0, 0) => None,
                    (queue, point) => Some(Fence::read(queue, point)?),
                };
                SessionRequest::SignalTimeline {
                    timeline,
                    point: body.point,
                    after,
                }
            }
            Kind::WatchTimeline => {
                let (timeline, point) = TimelinePointBody::read(&mut payload)?;
                SessionRequest::WatchTimeline { timeline, point }
            }
            Kind::DefaultBindQueue => {
                SessionRequest::DefaultBindQueue(SessionVm::from_raw(payload.head::<VmBody>()?.vm))
            }
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        payload.end()?;
        Ok((RequestId(header.request), request))
    }
}

#[cfg(test)]
mod tests;
