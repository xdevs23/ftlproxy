// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::{ChangeList, ExportId, ObjectId, QueueWatch, Range, RangeList, Watch, WatchId};
use crate::frame::{encode, len32, split};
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
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct CallBody {
    nr: u32,
    args_len: u32,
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

impl<B: AsRef<[u8]>> SessionRequest<B> {
    /// The request, with its byte parts borrowed.
    pub fn shared(&self) -> SessionRequest<&[u8]> {
        match self {
            SessionRequest::Call { nr, args, segments } => SessionRequest::Call {
                nr: *nr,
                args: args.as_ref(),
                segments: segments.as_ref(),
            },
            SessionRequest::Read(range) => SessionRequest::Read(*range),
            SessionRequest::Write(changes) => SessionRequest::Write(changes.shared()),
            SessionRequest::ReadChanged(ranges) => SessionRequest::ReadChanged(ranges.shared()),
            SessionRequest::Watch(watch) => SessionRequest::Watch(*watch),
            SessionRequest::WatchQueue(watch) => SessionRequest::WatchQueue(*watch),
            SessionRequest::CancelWatch { watch } => SessionRequest::CancelWatch { watch: *watch },
            SessionRequest::Export(object) => SessionRequest::Export(*object),
            SessionRequest::Import(export) => SessionRequest::Import(*export),
        }
    }

    /// # Errors
    ///
    /// Fails without memory in `out`.
    pub fn encode(&self, request: RequestId, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        match self {
            SessionRequest::Call { nr, args, segments } => {
                let (args, segments) = (args.as_ref(), segments.as_ref());
                let body = CallBody {
                    nr: *nr,
                    args_len: len32(args.len())?,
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
            SessionRequest::CancelWatch { watch } => {
                let body = WatchIdBody { watch: watch.0 };
                encode(out, Kind::CancelWatch, request, &[body.as_bytes()])
            }
            SessionRequest::Export(object) => encode_object(*object, Kind::Export, request, out),
            SessionRequest::Import(export) => {
                let body = ExportIdBody { export: export.0 };
                encode(out, Kind::Import, request, &[body.as_bytes()])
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
                }
            }
            Kind::Read => SessionRequest::Read(Range::read(&mut payload)?),
            Kind::Write => SessionRequest::Write(ChangeList::read(payload.rest())?),
            Kind::ReadChanged => SessionRequest::ReadChanged(RangeList::read(payload.rest())?),
            Kind::Watch => SessionRequest::Watch(Watch::read(&mut payload)?),
            Kind::WatchQueue => SessionRequest::WatchQueue(QueueWatch::read(&mut payload)?),
            Kind::CancelWatch => SessionRequest::CancelWatch {
                watch: WatchId(payload.head::<WatchIdBody>()?.watch),
            },
            Kind::Export => SessionRequest::Export(read_object(&mut payload)?),
            Kind::Import => {
                SessionRequest::Import(ExportId(payload.head::<ExportIdBody>()?.export))
            }
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        payload.end()?;
        Ok((RequestId(header.request), request))
    }
}

#[cfg(test)]
mod tests;
