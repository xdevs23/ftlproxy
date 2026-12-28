// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::{
    DisplayTimelinePointBody, Kind, ObjectBody, SessionBody, SessionObject, VersionBody,
    read_display_token,
};
#[cfg(doc)]
use super::{Event, Reply};
use crate::frame::{HEADER_LEN, Payload, encode, len32, split};
use crate::session::{Fence, ObjectId, QueueWatch, SessionVm, Watch, WatchId};
use crate::session_file::SessionFileBody;
use crate::{
    Buffer, DisplayToken, OutOfMemory, RequestId, SessionFile, SessionId, ShareId, WireError,
};

/// A request of the guest protocol. Every request gets exactly one [`Reply`].
#[derive(Debug, PartialEq, Eq)]
pub enum Request<B> {
    /// Opens the link. The reply is a [`Reply::Identity`]. A guest sends it once for each driver
    /// that binds the device, so the backend ends the sessions that are open when it arrives.
    Hello {
        /// The protocol version of the guest.
        version: u32,
    },
    /// Opens a session on a host file. The reply is a [`Reply::SessionOpened`].
    OpenSession {
        /// The host file of the session.
        file: SessionFile,
    },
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
    /// Maps the host file of a session from its start into the shared memory region, where the CPU
    /// of the guest accesses it. The mapping stays until a [`Request::UnmapFile`] of the session or
    /// the end of the session, and the backend never asks for its release, since a host file maps
    /// only what the calls of its session prepared. The reply is a [`Reply::FileMapped`]. A
    /// session whose file is mapped already keeps that mapping, and one of another length fails
    /// the request with `EBUSY`. A host file that the host kernel refuses to map fails it with the
    /// error of the host kernel.
    MapFile {
        /// The session.
        session: SessionId,
        /// The length of the mapping in bytes.
        len: u64,
    },
    /// Removes the mapping of the host file of a session from the shared memory region, after the
    /// guest maps none of its pages any more. The reply is a [`Reply::Done`].
    UnmapFile {
        /// The session.
        session: SessionId,
    },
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
    /// Starts a watch of the host file of a session, whose id the guest chooses under the rules of
    /// the executor protocol, as
    /// [`SessionRequest::WatchFile`](crate::session::SessionRequest::WatchFile) describes. The
    /// reply is a [`Reply::Done`], and an [`Event::WatchFired`] follows once the watch ends.
    WatchFile {
        /// The session.
        session: SessionId,
        /// The watch.
        watch: WatchId,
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
    /// Shares a host object under an id that the guest chooses, which no other share of the device
    /// has. Every session of the device may import the share until the guest releases it with a
    /// [`Request::ReleaseShare`] to the session of the object, also after that session closed.
    /// The reply is a [`Reply::Done`]. An id that another share has fails the request with
    /// `EEXIST`.
    Export {
        /// The object.
        object: SessionObject,
        /// The share.
        share: ShareId,
    },
    /// Gives a session an object of its own for the host object of a share. The reply is a
    /// [`Reply::Imported`]. A share that does not exist fails the request with `ENOENT`, and one
    /// whose host object the session has already with `EEXIST`.
    Import {
        /// The session that imports the share.
        session: SessionId,
        /// The share.
        share: ShareId,
    },
    /// Ends a share after the requests to its exporting session that came before: objects
    /// imported from it remain. The reply is a [`Reply::Done`]. A share that does not exist fails
    /// the request with `ENOENT`.
    ReleaseShare {
        /// The session that exported the share.
        exporter: SessionId,
        /// The share.
        share: ShareId,
    },
    /// Exports a host object for host display presentation. The reply is a
    /// [`Reply::DisplayBufferExported`] with the display token and size.
    ExportDisplayBuffer {
        /// The object to export.
        object: SessionObject,
    },
    /// Synchronizes guest CPU writes to an exported display buffer before host presentation. The
    /// reply is a [`Reply::Done`].
    SyncDisplayBuffer {
        /// The session that exported the buffer.
        session: SessionId,
        /// The display token of the exported buffer.
        token: DisplayToken,
    },
    /// Exports a display synchronization timeline for the session. The reply is a
    /// [`Reply::DisplayTimelineExported`] with the display token.
    ExportDisplayTimeline {
        /// The session that owns the display timeline.
        session: SessionId,
    },
    /// Signals a point on an exported display timeline, optionally after a fence on a rendering
    /// session's queue completes. The reply is a [`Reply::Done`].
    SignalDisplayTimeline {
        /// The session that owns the display timeline.
        session: SessionId,
        /// The display token of the timeline.
        token: DisplayToken,
        /// The timeline point to signal.
        point: u64,
        /// Optional rendering session and queue fence to wait for before signalling.
        after: Option<(SessionId, Fence)>,
    },
    /// Watches a point on an exported display timeline until the host signals it. The reply is a
    /// [`Reply::Done`], and an [`Event::DisplayTimelineSignalled`] follows once the point signals.
    WatchDisplayTimeline {
        /// The session that owns the display timeline.
        session: SessionId,
        /// The display token of the timeline.
        token: DisplayToken,
        /// The timeline point to watch.
        point: u64,
    },
    /// Releases an exported display buffer or timeline token. The reply is a [`Reply::Done`].
    ReleaseDisplay {
        /// The session that exported the token.
        session: SessionId,
        /// The display token to release.
        token: DisplayToken,
    },
    /// Gets the default bind queue of a VM in a session, as
    /// [`SessionRequest::DefaultBindQueue`](crate::session::SessionRequest::DefaultBindQueue)
    /// describes. The reply is a [`Reply::DefaultBindQueue`].
    DefaultBindQueue {
        /// The session that has the VM.
        session: SessionId,
        /// The VM that has the default bind queue.
        vm: SessionVm,
    },
}

/// The length of the frame of a [`Request::MapRegion`] or a [`Request::ReleaseAck`].
pub const OBJECT_REQUEST_LEN: usize = HEADER_LEN + size_of::<ObjectBody>();

/// The length of the frame of a [`Request::MapFile`].
pub const MAP_FILE_LEN: usize = HEADER_LEN + size_of::<MapFileBody>();

/// The length of the frame of a [`Request::UnmapFile`].
pub const UNMAP_FILE_LEN: usize = HEADER_LEN + size_of::<SessionBody>();

/// The length of the frame of a [`Request::WatchFile`] or a [`Request::CancelWatch`].
pub const CANCEL_WATCH_LEN: usize = HEADER_LEN + size_of::<SessionWatchIdBody>();

/// The length of the frame of a [`Request::HoldAck`].
pub const HOLD_ACK_LEN: usize = HEADER_LEN + size_of::<SessionBody>();

/// The length of the frame of a [`Request::Export`], a [`Request::Import`] or a
/// [`Request::ReleaseShare`].
pub const SHARE_REQUEST_LEN: usize = HEADER_LEN + size_of::<ExportBody>();

const _: () = assert!(size_of::<ExportBody>() == size_of::<SessionShareBody>());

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
struct MapFileBody {
    session: u32,
    reserved: u32,
    len: u64,
}

impl MapFileBody {
    fn encode(
        session: SessionId,
        len: u64,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        let body = MapFileBody {
            session: session.0,
            reserved: 0,
            len,
        };
        encode(out, Kind::MapFile, request, &[body.as_bytes()])
    }

    fn read<B>(payload: &mut Payload<'_>) -> Result<Request<B>, WireError> {
        let body: MapFileBody = payload.head()?;
        if body.reserved != 0 {
            return Err(WireError::Malformed);
        }
        Ok(Request::MapFile {
            session: SessionId(body.session),
            len: body.len,
        })
    }
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionWatchIdBody {
    session: u32,
    watch: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct ExportBody {
    session: u32,
    object: u32,
    share: u64,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionShareBody {
    session: u32,
    reserved: u32,
    share: u64,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionVmBody {
    session: u32,
    vm: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionTokenBody {
    session: u32,
    token: DisplayToken,
}

impl SessionTokenBody {
    fn encode(
        session: SessionId,
        token: DisplayToken,
        kind: Kind,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        let body = SessionTokenBody {
            session: session.0,
            token,
        };
        encode(out, kind, request, &[body.as_bytes()])
    }

    fn read(payload: &mut Payload<'_>) -> Result<(SessionId, DisplayToken), WireError> {
        let body: SessionTokenBody = payload.head()?;
        Ok((SessionId(body.session), read_display_token(body.token)?))
    }
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SignalDisplayTimelineBody {
    session: u32,
    after_session: u32,
    point: u64,
    after_point: u64,
    after_queue: u32,
    reserved: u32,
    token: DisplayToken,
}

impl SignalDisplayTimelineBody {
    fn encode(
        session: SessionId,
        token: DisplayToken,
        point: u64,
        after: Option<(SessionId, Fence)>,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        let (after_session, after_queue, after_point) = match after {
            Some((after_session, fence)) => (after_session.0, fence.queue.get(), fence.point.get()),
            None => (0, 0, 0),
        };
        let body = SignalDisplayTimelineBody {
            session: session.0,
            after_session,
            point,
            after_point,
            after_queue,
            reserved: 0,
            token,
        };
        encode(
            out,
            Kind::SignalDisplayTimeline,
            request,
            &[body.as_bytes()],
        )
    }

    fn read<B>(payload: &mut Payload<'_>) -> Result<Request<B>, WireError> {
        let body: SignalDisplayTimelineBody = payload.head()?;
        if body.reserved != 0 {
            return Err(WireError::Malformed);
        }
        let after = match (body.after_session, body.after_queue, body.after_point) {
            (0, 0, 0) => None,
            (after_session, after_queue, after_point) => Some((
                SessionId(after_session),
                Fence::read(after_queue, after_point)?,
            )),
        };
        Ok(Request::SignalDisplayTimeline {
            session: SessionId(body.session),
            token: read_display_token(body.token)?,
            point: body.point,
            after,
        })
    }
}

impl SessionWatchIdBody {
    fn encode(
        session: SessionId,
        watch: WatchId,
        kind: Kind,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        let body = SessionWatchIdBody {
            session: session.0,
            watch: watch.0,
        };
        encode(out, kind, request, &[body.as_bytes()])
    }

    fn read(payload: &mut Payload<'_>) -> Result<(SessionId, WatchId), WireError> {
        let body: SessionWatchIdBody = payload.head()?;
        Ok((SessionId(body.session), WatchId(body.watch)))
    }
}

impl SessionShareBody {
    fn new(session: SessionId, share: ShareId) -> SessionShareBody {
        SessionShareBody {
            session: session.0,
            reserved: 0,
            share: share.0,
        }
    }

    fn read(payload: &mut Payload<'_>) -> Result<(SessionId, ShareId), WireError> {
        let body: SessionShareBody = payload.head()?;
        if body.reserved != 0 {
            return Err(WireError::Malformed);
        }
        Ok((SessionId(body.session), ShareId(body.share)))
    }
}

impl SessionVmBody {
    fn new(session: SessionId, vm: SessionVm) -> SessionVmBody {
        SessionVmBody {
            session: session.0,
            vm: vm.raw(),
        }
    }

    fn encode(
        &self,
        kind: Kind,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        encode(out, kind, request, &[self.as_bytes()])
    }

    fn read(payload: &mut Payload<'_>) -> Result<(SessionId, SessionVm), WireError> {
        let body: SessionVmBody = payload.head()?;
        Ok((SessionId(body.session), SessionVm::from_raw(body.vm)))
    }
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
            Request::OpenSession { file } => file.encode(Kind::OpenSession, request, out),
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
            Request::MapFile { session, len } => MapFileBody::encode(*session, *len, request, out),
            Request::UnmapFile { session } => session.encode(Kind::UnmapFile, request, out),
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
            Request::WatchFile { session, watch } => {
                SessionWatchIdBody::encode(*session, *watch, Kind::WatchSessionFile, request, out)
            }
            Request::CancelWatch { session, watch } => {
                SessionWatchIdBody::encode(*session, *watch, Kind::CancelSessionWatch, request, out)
            }
            Request::HoldAck(session) => session.encode(Kind::HoldAck, request, out),
            Request::Export { object, share } => {
                let body = ExportBody {
                    session: object.session.0,
                    object: object.object.get(),
                    share: share.0,
                };
                encode(out, Kind::ExportShare, request, &[body.as_bytes()])
            }
            Request::Import { session, share } => {
                let body = SessionShareBody::new(*session, *share);
                encode(out, Kind::ImportShare, request, &[body.as_bytes()])
            }
            Request::ReleaseShare { exporter, share } => {
                let body = SessionShareBody::new(*exporter, *share);
                encode(out, Kind::ReleaseShare, request, &[body.as_bytes()])
            }
            Request::ExportDisplayBuffer { object } => {
                object.encode(Kind::ExportDisplayBuffer, request, out)
            }
            Request::SyncDisplayBuffer { session, token } => {
                SessionTokenBody::encode(*session, *token, Kind::SyncDisplayBuffer, request, out)
            }
            Request::ExportDisplayTimeline { session } => {
                session.encode(Kind::ExportDisplayTimeline, request, out)
            }
            Request::SignalDisplayTimeline {
                session,
                token,
                point,
                after,
            } => SignalDisplayTimelineBody::encode(*session, *token, *point, *after, request, out),
            Request::WatchDisplayTimeline {
                session,
                token,
                point,
            } => DisplayTimelinePointBody::encode(
                *session,
                *token,
                *point,
                Kind::WatchDisplayTimeline,
                request,
                out,
            ),
            Request::ReleaseDisplay { session, token } => {
                SessionTokenBody::encode(*session, *token, Kind::ReleaseDisplay, request, out)
            }
            Request::DefaultBindQueue { session, vm } => SessionVmBody::new(*session, *vm).encode(
                Kind::SessionDefaultBindQueue,
                request,
                out,
            ),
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
            Kind::OpenSession => Request::OpenSession {
                file: payload.head::<SessionFileBody>()?.try_into()?,
            },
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
            Kind::MapFile => MapFileBody::read(&mut payload)?,
            Kind::UnmapFile => Request::UnmapFile {
                session: SessionId::read(&mut payload)?,
            },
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
            Kind::WatchSessionFile => {
                let (session, watch) = SessionWatchIdBody::read(&mut payload)?;
                Request::WatchFile { session, watch }
            }
            Kind::CancelSessionWatch => {
                let (session, watch) = SessionWatchIdBody::read(&mut payload)?;
                Request::CancelWatch { session, watch }
            }
            Kind::HoldAck => Request::HoldAck(SessionId::read(&mut payload)?),
            Kind::ExportShare => {
                let body: ExportBody = payload.head()?;
                Request::Export {
                    object: SessionObject {
                        session: SessionId(body.session),
                        object: ObjectId::read(body.object)?,
                    },
                    share: ShareId(body.share),
                }
            }
            Kind::ImportShare => {
                let (session, share) = SessionShareBody::read(&mut payload)?;
                Request::Import { session, share }
            }
            Kind::ReleaseShare => {
                let (exporter, share) = SessionShareBody::read(&mut payload)?;
                Request::ReleaseShare { exporter, share }
            }
            Kind::ExportDisplayBuffer => Request::ExportDisplayBuffer {
                object: SessionObject::read(&mut payload)?,
            },
            Kind::SyncDisplayBuffer => {
                let (session, token) = SessionTokenBody::read(&mut payload)?;
                Request::SyncDisplayBuffer { session, token }
            }
            Kind::ExportDisplayTimeline => Request::ExportDisplayTimeline {
                session: SessionId::read(&mut payload)?,
            },
            Kind::SignalDisplayTimeline => SignalDisplayTimelineBody::read(&mut payload)?,
            Kind::WatchDisplayTimeline => {
                let (session, token, point) = DisplayTimelinePointBody::read(&mut payload)?;
                Request::WatchDisplayTimeline {
                    session,
                    token,
                    point,
                }
            }
            Kind::ReleaseDisplay => {
                let (session, token) = SessionTokenBody::read(&mut payload)?;
                Request::ReleaseDisplay { session, token }
            }
            Kind::SessionDefaultBindQueue => {
                let (session, vm) = SessionVmBody::read(&mut payload)?;
                Request::DefaultBindQueue { session, vm }
            }
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        payload.end()?;
        Ok((RequestId(header.request), request))
    }
}

#[cfg(test)]
mod tests;
