// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

#[cfg(doc)]
use super::Request;
use super::{
    DisplayTimelinePointBody, Kind, ObjectBody, SessionBody, SessionObject, longest,
    userspace_errno,
};
use crate::frame::{encode, split};
use crate::session::{Fence, QueueId, WatchId};
use crate::{Buffer, DisplayToken, Errno, OutOfMemory, RequestId, SessionId, WireError};

/// A message from the backend that is not the reply to a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// The host lost sessions.
    Lost(Loss),
    /// The backend needs the room of a host object in the shared memory region. It unmaps the
    /// object once the guest confirmed with a [`Request::ReleaseAck`] that it maps none of its
    /// pages from the region any more.
    Release(SessionObject),
    /// The work of every point of the timeline of a queue of a session up to a point
    /// completed, and the objects that the guest accesses have what it wrote.
    FenceSignalled {
        /// The session.
        session: SessionId,
        /// The queue and the point.
        fence: Fence,
    },
    /// A watch of a session ended: its comparison held, or it failed with the error number. The
    /// objects that the guest accesses have what the work of the GPU wrote before.
    WatchFired {
        /// The session.
        session: SessionId,
        /// The watch.
        watch: WatchId,
        /// Whether the comparison held.
        result: Result<(), Errno>,
    },
    /// The backend is about to bring what work of the GPU wrote into the bytes of the objects of a
    /// session that the guest accesses. It starts once the guest confirmed with a
    /// [`Request::HoldAck`] that the program of the session maps none of those bytes, and ends with
    /// the [`Event::Resume`] of the session, so that the program never sees part of what the work
    /// wrote.
    Hold(SessionId),
    /// The backend brought what work of the GPU wrote into the objects of a session, which the
    /// program of the session may map again.
    Resume(SessionId),
    /// A watched point on an exported display timeline has been signalled by the host.
    DisplayTimelineSignalled {
        /// The session that owns the display timeline.
        session: SessionId,
        /// The display token of the timeline.
        token: DisplayToken,
        /// The timeline point that signalled.
        point: u64,
    },
    /// A queue of a session has been banned by the host driver and will not run further work.
    QueueBanned {
        /// The session.
        session: SessionId,
        /// The banned queue.
        queue: QueueId,
    },
}

/// What the host lost.
#[derive(Debug, PartialEq, Eq)]
pub enum Loss {
    /// A session. Its forwarded ioctls fail after this event.
    Session {
        /// The session.
        session: SessionId,
        /// The error that ended it.
        reason: Errno,
    },
    /// The device. Every session is gone.
    Device,
}

/// The length of the longest event frame, for sizing the buffers that receive events.
pub const EVENT_LEN: usize = longest(&[
    size_of::<SessionLostBody>(),
    0,
    size_of::<ObjectBody>(),
    size_of::<SessionFenceBody>(),
    size_of::<SessionWatchFiredBody>(),
    size_of::<SessionBody>(),
    size_of::<DisplayTimelinePointBody>(),
    size_of::<SessionQueueBody>(),
]);

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionLostBody {
    session: u32,
    reason: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionFenceBody {
    session: u32,
    queue: u32,
    point: u64,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionWatchFiredBody {
    session: u32,
    watch: u32,
    errno: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionQueueBody {
    session: u32,
    queue: u32,
}

impl Event {
    /// # Errors
    ///
    /// Fails without memory in `out`.
    pub fn encode(&self, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        let request = RequestId(0);
        match self {
            Event::Lost(Loss::Session { session, reason }) => {
                let body = SessionLostBody {
                    session: session.0,
                    reason: reason.get(),
                };
                encode(out, Kind::SessionLost, request, &[body.as_bytes()])
            }
            Event::Lost(Loss::Device) => encode(out, Kind::DeviceLost, request, &[]),
            Event::Release(of) => of.encode(Kind::Release, request, out),
            Event::FenceSignalled { session, fence } => {
                let body = SessionFenceBody {
                    session: session.0,
                    queue: fence.queue.get(),
                    point: fence.point.get(),
                };
                encode(
                    out,
                    Kind::SessionFenceSignalled,
                    request,
                    &[body.as_bytes()],
                )
            }
            Event::WatchFired {
                session,
                watch,
                result,
            } => {
                let body = SessionWatchFiredBody {
                    session: session.0,
                    watch: watch.0,
                    errno: result.err().map_or(0, Errno::get),
                };
                encode(out, Kind::SessionWatchFired, request, &[body.as_bytes()])
            }
            Event::Hold(session) => session.encode(Kind::Hold, request, out),
            Event::Resume(session) => session.encode(Kind::Resume, request, out),
            Event::DisplayTimelineSignalled {
                session,
                token,
                point,
            } => DisplayTimelinePointBody::encode(
                *session,
                *token,
                *point,
                Kind::DisplayTimelineSignalled,
                request,
                out,
            ),
            Event::QueueBanned { session, queue } => {
                let body = SessionQueueBody {
                    session: session.0,
                    queue: queue.get(),
                };
                encode(out, Kind::SessionQueueBanned, request, &[body.as_bytes()])
            }
        }
    }

    /// # Errors
    ///
    /// Fails when the frame is not an event of this protocol.
    pub fn decode(frame: &mut [u8]) -> Result<Event, WireError> {
        let (header, mut payload) = split(frame)?;
        let event = match Kind::of(header.kind)? {
            Kind::SessionLost => {
                let body: SessionLostBody = payload.head()?;
                Event::Lost(Loss::Session {
                    session: SessionId(body.session),
                    reason: userspace_errno(body.reason)?,
                })
            }
            Kind::DeviceLost => Event::Lost(Loss::Device),
            Kind::Release => Event::Release(SessionObject::read(&mut payload)?),
            Kind::SessionFenceSignalled => {
                let body: SessionFenceBody = payload.head()?;
                Event::FenceSignalled {
                    session: SessionId(body.session),
                    fence: Fence::read(body.queue, body.point)?,
                }
            }
            Kind::SessionWatchFired => {
                let body: SessionWatchFiredBody = payload.head()?;
                Event::WatchFired {
                    session: SessionId(body.session),
                    watch: WatchId(body.watch),
                    result: match body.errno {
                        0 => Ok(()),
                        value => Err(userspace_errno(value)?),
                    },
                }
            }
            Kind::Hold => Event::Hold(SessionId::read(&mut payload)?),
            Kind::Resume => Event::Resume(SessionId::read(&mut payload)?),
            Kind::DisplayTimelineSignalled => {
                let (session, token, point) = DisplayTimelinePointBody::read(&mut payload)?;
                Event::DisplayTimelineSignalled {
                    session,
                    token,
                    point,
                }
            }
            Kind::SessionQueueBanned => {
                let body: SessionQueueBody = payload.head()?;
                Event::QueueBanned {
                    session: SessionId(body.session),
                    queue: QueueId::read(body.queue)?,
                }
            }
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        payload.end()?;
        Ok(event)
    }
}

#[cfg(test)]
mod tests;
