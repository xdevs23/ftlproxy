// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes, TryFromBytes};

use crate::frame::{HEADER_LEN, Payload, encode};
use ftlproxy_uapi::linux;

use crate::session::{ObjectId, QueueId};
use crate::{Buffer, DisplayToken, Errno, OutOfMemory, RequestId, SessionId, WireError};

mod event;
mod reply;
mod request;

pub use event::{EVENT_LEN, Event, Loss};
pub(crate) use reply::failed;
pub use reply::{
    Called, DeviceIdentity, DrmVersion, HELLO_REPLY_LEN, Identity, REPLY_LEN, Reply, called_len,
    max_called_segments,
};
pub use request::{
    CANCEL_WATCH_LEN, Call, HOLD_ACK_LEN, MAP_FILE_LEN, OBJECT_REQUEST_LEN, Request,
    SHARE_REQUEST_LEN, UNMAP_FILE_LEN, call_len,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable)]
#[repr(u16)]
pub(crate) enum Kind {
    Hello = 1,
    Identity = 2,
    OpenSession = 3,
    SessionOpened = 4,
    CloseSession = 5,
    SessionClosed = 6,
    Call = 7,
    Called = 8,
    Failed = 9,
    SessionLost = 10,
    DeviceLost = 11,
    ControlHello = 12,
    Device = 13,
    Status = 14,
    StatusReport = 15,
    TooShort = 16,
    ExecCall = 17,
    Executed = 18,
    Read = 19,
    Bytes = 20,
    Write = 21,
    ReadChanged = 22,
    Changes = 23,
    Watch = 24,
    CancelWatch = 25,
    Done = 26,
    FenceSignalled = 27,
    WatchFired = 28,
    Lost = 29,
    MapRegion = 30,
    Mapped = 31,
    ReleaseAck = 32,
    Released = 33,
    Release = 34,
    WatchSession = 35,
    CancelSessionWatch = 36,
    SessionDone = 37,
    SessionFenceSignalled = 38,
    SessionWatchFired = 39,
    Hold = 40,
    HoldAck = 41,
    Held = 42,
    Resume = 43,
    WatchQueue = 44,
    WatchSessionQueue = 45,
    ReleaseRegion = 46,
    ExportShare = 47,
    ImportShare = 48,
    ReleaseShare = 49,
    Imported = 50,
    Export = 51,
    Exported = 52,
    Import = 53,
    ReleaseExport = 54,
    OpenSessionStream = 55,
    ExportDisplayBuffer = 56,
    SyncDisplayBuffer = 57,
    ExportDisplayTimeline = 58,
    SignalDisplayTimeline = 59,
    WatchDisplayTimeline = 60,
    ReleaseDisplay = 61,
    DisplayBufferExported = 62,
    DisplayTimelineExported = 63,
    DisplayTimelineSignalled = 64,
    ExportTimeline = 65,
    TimelineExported = 66,
    SignalTimeline = 67,
    WatchTimeline = 68,
    TimelineSignalled = 69,
    QueueBanned = 70,
    SessionQueueBanned = 71,
    DefaultBindQueue = 72,
    SessionDefaultBindQueue = 73,
    DefaultBindQueueId = 74,
    MapFile = 75,
    UnmapFile = 76,
    FileMapped = 77,
    WatchFile = 78,
    WatchSessionFile = 79,
}

impl Kind {
    pub(crate) fn of(raw: u16) -> Result<Kind, WireError> {
        Kind::try_read_from_bytes(raw.as_bytes()).map_err(|_| WireError::UnexpectedKind(raw))
    }
}

/// A host object, by its session and the id that the backend gave it there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionObject {
    /// The session.
    pub session: SessionId,
    /// The object, by the id that the backend gave it.
    pub object: ObjectId,
}

const fn longest(bodies: &[usize]) -> usize {
    let mut longest = 0;
    let mut index = 0;
    while index < bodies.len() {
        if bodies[index] > longest {
            longest = bodies[index];
        }
        index += 1;
    }
    HEADER_LEN + longest
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct VersionBody {
    pub(crate) version: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct SessionBody {
    session: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct ErrnoBody {
    pub(crate) errno: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct ObjectBody {
    session: u32,
    object: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct ObjectIdBody {
    pub(crate) object: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct QueueIdBody {
    queue: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct DisplayTimelinePointBody {
    pub(crate) session: u32,
    pub(crate) reserved: u32,
    pub(crate) point: u64,
    pub(crate) token: DisplayToken,
}

pub(crate) fn read_display_token(token: DisplayToken) -> Result<DisplayToken, WireError> {
    if token.is_zero() {
        return Err(WireError::Malformed);
    }
    Ok(token)
}

impl DisplayTimelinePointBody {
    pub(crate) fn encode(
        session: SessionId,
        token: DisplayToken,
        point: u64,
        kind: Kind,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        let body = DisplayTimelinePointBody {
            session: session.0,
            reserved: 0,
            point,
            token,
        };
        encode(out, kind, request, &[body.as_bytes()])
    }

    pub(crate) fn read(
        payload: &mut Payload<'_>,
    ) -> Result<(SessionId, DisplayToken, u64), WireError> {
        let body: DisplayTimelinePointBody = payload.head()?;
        if body.reserved != 0 {
            return Err(WireError::Malformed);
        }
        Ok((
            SessionId(body.session),
            read_display_token(body.token)?,
            body.point,
        ))
    }
}

pub(crate) fn encode_object(
    object: ObjectId,
    kind: Kind,
    request: RequestId,
    out: &mut impl Buffer,
) -> Result<(), OutOfMemory> {
    let body = ObjectIdBody {
        object: object.get(),
    };
    encode(out, kind, request, &[body.as_bytes()])
}

pub(crate) fn read_object(payload: &mut Payload<'_>) -> Result<ObjectId, WireError> {
    ObjectId::read(payload.head::<ObjectIdBody>()?.object)
}

pub(crate) fn encode_queue(
    queue: QueueId,
    kind: Kind,
    request: RequestId,
    out: &mut impl Buffer,
) -> Result<(), OutOfMemory> {
    let body = QueueIdBody { queue: queue.get() };
    encode(out, kind, request, &[body.as_bytes()])
}

pub(crate) fn read_queue(payload: &mut Payload<'_>) -> Result<QueueId, WireError> {
    QueueId::read(payload.head::<QueueIdBody>()?.queue)
}

pub(crate) fn userspace_errno(value: u32) -> Result<Errno, WireError> {
    match Errno::new(value) {
        Some(errno) if value <= linux::EHWPOISON => Ok(errno),
        _ => Err(WireError::Malformed),
    }
}

impl SessionId {
    fn encode(
        self,
        kind: Kind,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        let body = SessionBody { session: self.0 };
        encode(out, kind, request, &[body.as_bytes()])
    }

    fn read(payload: &mut Payload<'_>) -> Result<SessionId, WireError> {
        Ok(SessionId(payload.head::<SessionBody>()?.session))
    }
}

impl SessionObject {
    fn encode(
        self,
        kind: Kind,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        let body = ObjectBody {
            session: self.session.0,
            object: self.object.get(),
        };
        encode(out, kind, request, &[body.as_bytes()])
    }

    fn read(payload: &mut Payload<'_>) -> Result<SessionObject, WireError> {
        let body: ObjectBody = payload.head()?;
        Ok(SessionObject {
            session: SessionId(body.session),
            object: ObjectId::read(body.object)?,
        })
    }
}

#[cfg(test)]
mod tests;
