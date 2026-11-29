// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

#[cfg(doc)]
use super::{Event, Reply};
use super::{Kind, ObjectBody, SessionBody, SessionObject, VersionBody};
use crate::frame::{HEADER_LEN, encode, len32, split};
use crate::session::{QueueWatch, Watch, WatchId};
use crate::{Buffer, OutOfMemory, RequestId, SessionId, WireError};

/// A request of the guest protocol. Every request gets exactly one [`Reply`].
#[derive(Debug, PartialEq, Eq)]
pub enum Request<B> {
    /// Opens the link. The reply is a [`Reply::Identity`]. A guest sends it once for each driver
    /// that binds the device, so the backend ends the sessions that are open when it arrives.
    Hello {
        /// The protocol version of the guest.
        version: u32,
    },
    /// Opens a session. The reply is a [`Reply::SessionOpened`].
    OpenSession,
    /// Ends a session and frees everything the host has for it. The reply is a
    /// [`Reply::SessionClosed`].
    CloseSession {
        /// The session.
        session: SessionId,
    },
    /// Forwards one ioctl. The reply is a [`Reply::Called`].
    Call(Call<B>),
    /// Maps a host object into the shared memory region, where the CPU of the guest accesses it.
    /// The reply is a [`Reply::Mapped`].
    MapRegion(SessionObject),
    /// Confirms an [`Event::Release`] of a host object: the guest maps none of its pages from the
    /// shared memory region any more, and maps them again only after a new
    /// [`Request::MapRegion`]. The reply is a [`Reply::Released`].
    ReleaseAck(SessionObject),
    /// Releases the shared memory region as the last request before the guest resets the device:
    /// the guest maps none of its pages any more, and sends no other request before the reset. The
    /// backend ends every session, as a reset of the device does, so the requests that are still
    /// on the rings get no reply, and removes every mapping of the region. The reply is a
    /// [`Reply::Released`], once the frontend maps nothing in the region.
    ReleaseRegion,
    /// Starts a watch of a session, whose id the guest chooses under the rules of the executor
    /// protocol. The reply is a [`Reply::Done`], and an [`Event::WatchFired`] follows once the
    /// watch ends, after the backend brought the bytes that the work of the GPU changed into the
    /// objects that the guest accesses.
    Watch {
        /// The session.
        session: SessionId,
        /// The watch.
        watch: Watch,
    },
    /// Starts a watch of a queue of a session, whose id the guest chooses under the rules of
    /// the executor protocol. The reply is a [`Reply::Done`], and an [`Event::WatchFired`] follows
    /// once the watch ends, after the backend brought the bytes that the work of the queue changed
    /// into the objects that the guest accesses. A queue that no longer runs work fails the
    /// request with `EIO`, after the backend brought those bytes.
    WatchQueue {
        /// The session.
        session: SessionId,
        /// The watch.
        watch: QueueWatch,
    },
    /// Cancels a watch of a session if it runs. The reply is a [`Reply::Done`], after which no
    /// [`Event::WatchFired`] of the watch comes. One may come before it.
    CancelWatch {
        /// The session.
        session: SessionId,
        /// The watch.
        watch: WatchId,
    },
    /// Confirms an [`Event::Hold`] of a session: the program of the session maps none of the
    /// bytes of its objects, and maps them again only after the [`Event::Resume`] of the session.
    /// The reply is a [`Reply::Held`].
    HoldAck(SessionId),
}

/// The length of the frame of a [`Request::MapRegion`] or a [`Request::ReleaseAck`].
pub const OBJECT_REQUEST_LEN: usize = HEADER_LEN + size_of::<ObjectBody>();

/// The length of the frame of a [`Request::CancelWatch`].
pub const CANCEL_WATCH_LEN: usize = HEADER_LEN + size_of::<SessionWatchIdBody>();

/// The length of the frame of a [`Request::HoldAck`].
pub const HOLD_ACK_LEN: usize = HEADER_LEN + size_of::<SessionBody>();

/// One forwarded ioctl.
#[derive(Debug, PartialEq, Eq)]
pub struct Call<B> {
    /// The session of the guest file the ioctl was issued on.
    pub session: SessionId,
    /// The ioctl number.
    pub nr: u32,
    /// The argument struct, with every pointer field 0.
    pub args: B,
    /// The bytes behind the pointers that are sent to the host, as a [`crate::segment`] list in the
    /// order of the walk.
    pub segments: B,
    /// The guest pages that the names of the call refer to, as a [`crate::pages`] list in the order
    /// of the walk.
    pub pages: B,
}

/// The length of the frame of a [`Request::Call`] with `args` argument bytes, `segments` segment
/// list bytes and `pages` page list bytes, for preparing a request before its contents are known.
#[must_use]
pub const fn call_len(args: usize, segments: usize, pages: usize) -> usize {
    HEADER_LEN + size_of::<CallBody>() + args + segments + pages
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct CallBody {
    session: u32,
    nr: u32,
    args_len: u32,
    segments_len: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionWatchIdBody {
    session: u32,
    watch: u32,
}

impl<B: AsRef<[u8]>> Request<B> {
    /// # Errors
    ///
    /// Fails without memory in `out`.
    pub fn encode(&self, request: RequestId, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        match self {
            Request::Hello { version } => {
                let body = VersionBody { version: *version };
                encode(out, Kind::Hello, request, &[body.as_bytes()])
            }
            Request::OpenSession => encode(out, Kind::OpenSession, request, &[]),
            Request::CloseSession { session } => {
                let body = SessionBody { session: session.0 };
                encode(out, Kind::CloseSession, request, &[body.as_bytes()])
            }
            Request::Call(call) => {
                let (args, segments) = (call.args.as_ref(), call.segments.as_ref());
                let body = CallBody {
                    session: call.session.0,
                    nr: call.nr,
                    args_len: len32(args.len())?,
                    segments_len: len32(segments.len())?,
                };
                let parts = [body.as_bytes(), args, segments, call.pages.as_ref()];
                encode(out, Kind::Call, request, &parts)
            }
            Request::MapRegion(of) => of.encode(Kind::MapRegion, request, out),
            Request::ReleaseAck(of) => of.encode(Kind::ReleaseAck, request, out),
            Request::ReleaseRegion => encode(out, Kind::ReleaseRegion, request, &[]),
            Request::Watch { session, watch } => {
                let head = SessionBody { session: session.0 };
                let body = watch.body();
                let parts = [head.as_bytes(), body.as_bytes()];
                encode(out, Kind::WatchSession, request, &parts)
            }
            Request::WatchQueue { session, watch } => {
                let head = SessionBody { session: session.0 };
                let body = watch.body();
                let parts = [head.as_bytes(), body.as_bytes()];
                encode(out, Kind::WatchSessionQueue, request, &parts)
            }
            Request::CancelWatch { session, watch } => {
                let body = SessionWatchIdBody {
                    session: session.0,
                    watch: watch.0,
                };
                encode(out, Kind::CancelSessionWatch, request, &[body.as_bytes()])
            }
            Request::HoldAck(session) => session.encode(Kind::HoldAck, request, out),
        }
    }
}

impl<'a> Request<&'a mut [u8]> {
    /// # Errors
    ///
    /// Fails when the frame is not a request of this protocol.
    pub fn decode(frame: &'a mut [u8]) -> Result<(RequestId, Self), WireError> {
        let (header, mut payload) = split(frame)?;
        let request = match Kind::of(header.kind)? {
            Kind::Hello => Request::Hello {
                version: payload.head::<VersionBody>()?.version,
            },
            Kind::OpenSession => Request::OpenSession,
            Kind::CloseSession => Request::CloseSession {
                session: SessionId(payload.head::<SessionBody>()?.session),
            },
            Kind::Call => {
                let body: CallBody = payload.head()?;
                Request::Call(Call {
                    session: SessionId(body.session),
                    nr: body.nr,
                    args: payload.bytes(body.args_len as usize)?,
                    segments: payload.bytes(body.segments_len as usize)?,
                    pages: payload.rest(),
                })
            }
            Kind::MapRegion => Request::MapRegion(SessionObject::read(&mut payload)?),
            Kind::ReleaseAck => Request::ReleaseAck(SessionObject::read(&mut payload)?),
            Kind::ReleaseRegion => Request::ReleaseRegion,
            Kind::WatchSession => Request::Watch {
                session: SessionId(payload.head::<SessionBody>()?.session),
                watch: Watch::read(&mut payload)?,
            },
            Kind::WatchSessionQueue => Request::WatchQueue {
                session: SessionId(payload.head::<SessionBody>()?.session),
                watch: QueueWatch::read(&mut payload)?,
            },
            Kind::CancelSessionWatch => {
                let body: SessionWatchIdBody = payload.head()?;
                Request::CancelWatch {
                    session: SessionId(body.session),
                    watch: WatchId(body.watch),
                }
            }
            Kind::HoldAck => Request::HoldAck(SessionId::read(&mut payload)?),
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        payload.end()?;
        Ok((RequestId(header.request), request))
    }
}

#[cfg(test)]
mod tests;
