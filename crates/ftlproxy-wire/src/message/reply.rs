// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

#[cfg(doc)]
use super::{Call, Request};
use super::{
    ErrnoBody, Kind, ObjectIdBody, QueueIdBody, SessionBody, encode_object, encode_queue, longest,
    read_display_token, read_object, read_queue, userspace_errno,
};
use crate::frame::{HEADER_LEN, Payload, encode, len32, split};
use crate::session::{EXECUTED_HEAD_LEN, Executed, ObjectId, QueueId};
use crate::{
    Buffer, CharacterMinors, DisplayToken, Errno, OutOfMemory, PciConfigHeader, RequestId,
    SessionId, WireError,
};

/// The reply to a [`Request`].
#[derive(Debug, PartialEq, Eq)]
pub enum Reply<B> {
    /// The host device, in reply to [`Request::Hello`].
    Identity(Identity<B>),
    /// The new session.
    SessionOpened {
        /// The session.
        session: SessionId,
    },
    /// The session is closed.
    SessionClosed,
    /// The result of a [`Call`], with the point that the work it submitted signals, if any.
    Called(Executed<B>),
    /// Where the object of a [`Request::MapRegion`] lies in the shared memory region.
    Mapped {
        /// The offset of its first byte from the start of the region.
        offset: u64,
    },
    /// Where the file of a [`Request::MapFile`] lies in the shared memory region.
    FileMapped {
        /// The offset of its first byte from the start of the region.
        offset: u64,
        /// Whether the host kernel lets the mapping write, which it decides for the memory that
        /// the calls of the session prepared.
        writable: bool,
    },
    /// The reply to a [`Request::ReleaseAck`] and a [`Request::ReleaseRegion`].
    Released,
    /// The reply to a [`Request::UnmapFile`], a [`Request::Watch`], a [`Request::WatchQueue`], a
    /// [`Request::WatchFile`], a [`Request::CancelWatch`], a [`Request::Export`], a
    /// [`Request::ReleaseShare`], a
    /// [`Request::SyncDisplayBuffer`], a [`Request::SignalDisplayTimeline`], a
    /// [`Request::WatchDisplayTimeline`] and a [`Request::ReleaseDisplay`].
    Done,
    /// The reply to a [`Request::HoldAck`].
    Held,
    /// The object that a [`Request::Import`] gave its session.
    Imported {
        /// The object, by the id that the backend gave it in the importing session.
        object: ObjectId,
    },
    /// The display buffer exported by a [`Request::ExportDisplayBuffer`].
    DisplayBufferExported {
        /// The display token identifying the exported host buffer.
        token: DisplayToken,
        /// The buffer size in bytes.
        size: u64,
    },
    /// The display timeline exported by a [`Request::ExportDisplayTimeline`].
    DisplayTimelineExported {
        /// The display token identifying the exported host timeline.
        token: DisplayToken,
    },
    /// The default bind queue for a [`Request::DefaultBindQueue`].
    DefaultBindQueue {
        /// The queue, by the id that the executor gave it in the session.
        queue: QueueId,
    },
    /// The request could not run at all.
    Failed(Errno),
    /// The reply does not fit the buffer of the request. A guest whose request has no effect on
    /// the host, such as [`Request::Hello`], sends it again with a buffer of `needed` bytes.
    TooShort {
        /// The size of the buffer that the reply needs.
        needed: u32,
    },
}

/// What the guest needs to present the host device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity<B> {
    /// The protocol version of the backend.
    pub version: u32,
    /// The host device.
    pub device: DeviceIdentity<B>,
}

/// The identity of a host device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceIdentity<B> {
    /// The PCI configuration header of the device.
    pub pci_config: PciConfigHeader,
    /// The reply of its DRM driver to `DRM_IOCTL_VERSION`.
    pub drm: DrmVersion<B>,
    /// The minors of the host files of the character devices of its vendor.
    pub character_minors: CharacterMinors<B>,
}

/// A `DRM_IOCTL_VERSION` reply, with the strings as bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrmVersion<B> {
    /// The major version.
    pub major: i32,
    /// The minor version.
    pub minor: i32,
    /// The patch level.
    pub patch: i32,
    /// The driver name.
    pub name: B,
    /// The driver date.
    pub date: B,
    /// The driver description.
    pub desc: B,
}

/// The result of a forwarded ioctl.
#[derive(Debug, PartialEq, Eq)]
pub struct Called<B> {
    /// What the ioctl returned. A successful ioctl has the bytes behind the pointers that return
    /// to the guest, as a [`crate::segment`] list in the order of the walk. A failed one returns
    /// no bytes.
    pub result: Result<B, Errno>,
    /// The argument struct after the ioctl, with every pointer field 0.
    pub args: B,
}

/// The longest frame a [`Reply::Called`] with `args` argument bytes and `segments` segment list
/// bytes can take, for sizing the buffer that receives a reply.
#[must_use]
pub const fn called_len(args: usize, segments: usize) -> usize {
    HEADER_LEN + EXECUTED_HEAD_LEN + args + segments
}

/// The largest returning segment list, in bytes, that fits in a [`Reply::Called`] or
/// [`crate::session::SessionReply::Executed`] frame alongside `args` argument bytes, or `None`
/// when `args` alone exceeds the 32-bit frame payload limit.
#[must_use]
pub fn max_called_segments(args: usize) -> Option<u32> {
    let head = u32::try_from(EXECUTED_HEAD_LEN).ok()?;
    let args = u32::try_from(args).ok()?;
    u32::MAX.checked_sub(head)?.checked_sub(args)
}

/// The length of the reply buffer that a guest sends [`Request::Hello`] with: an [`Identity`]
/// whose DRM strings are empty and whose vendor has no character device. The backend replies with
/// [`Reply::TooShort`] when the strings and the character devices of its device need more.
pub const HELLO_REPLY_LEN: usize = HEADER_LEN + size_of::<IdentityBody>() + size_of::<DeviceBody>();

/// The length of the longest reply frame to [`Request::OpenSession`],
/// [`Request::CloseSession`], [`Request::MapRegion`], [`Request::MapFile`], [`Request::UnmapFile`],
/// [`Request::ReleaseAck`], [`Request::ReleaseRegion`], [`Request::Watch`], [`Request::WatchQueue`],
/// [`Request::WatchFile`], [`Request::CancelWatch`], [`Request::HoldAck`], [`Request::Export`], [`Request::Import`],
/// [`Request::ReleaseShare`] and [`Request::DefaultBindQueue`]: the longest of the replies whose
/// frames have a fixed length.
pub const REPLY_LEN: usize = longest(&[
    size_of::<SessionBody>(),
    0,
    size_of::<OffsetBody>(),
    size_of::<FileMappedBody>(),
    size_of::<ObjectIdBody>(),
    size_of::<DisplayBufferExportedBody>(),
    size_of::<DisplayTokenBody>(),
    size_of::<QueueIdBody>(),
    size_of::<ErrnoBody>(),
    size_of::<LenBody>(),
]);

#[cfg(any(test, feature = "alloc"))]
mod owned {
    use alloc::vec::Vec;

    use super::{Called, DeviceIdentity, DrmVersion, Identity, Reply};

    impl Reply<&mut [u8]> {
        #[must_use]
        pub fn into_owned(self) -> Reply<Vec<u8>> {
            match self {
                Reply::Identity(identity) => Reply::Identity(Identity {
                    version: identity.version,
                    device: identity.device.into_owned(),
                }),
                Reply::SessionOpened { session } => Reply::SessionOpened { session },
                Reply::SessionClosed => Reply::SessionClosed,
                Reply::Called(executed) => Reply::Called(executed.into_owned()),
                Reply::Mapped { offset } => Reply::Mapped { offset },
                Reply::FileMapped { offset, writable } => Reply::FileMapped { offset, writable },
                Reply::Released => Reply::Released,
                Reply::Done => Reply::Done,
                Reply::Held => Reply::Held,
                Reply::Imported { object } => Reply::Imported { object },
                Reply::DisplayBufferExported { token, size } => {
                    Reply::DisplayBufferExported { token, size }
                }
                Reply::DisplayTimelineExported { token } => {
                    Reply::DisplayTimelineExported { token }
                }
                Reply::DefaultBindQueue { queue } => Reply::DefaultBindQueue { queue },
                Reply::Failed(errno) => Reply::Failed(errno),
                Reply::TooShort { needed } => Reply::TooShort { needed },
            }
        }
    }

    impl DeviceIdentity<&mut [u8]> {
        #[must_use]
        pub fn into_owned(self) -> DeviceIdentity<Vec<u8>> {
            let drm = self.drm;
            DeviceIdentity {
                pci_config: self.pci_config,
                drm: DrmVersion {
                    major: drm.major,
                    minor: drm.minor,
                    patch: drm.patch,
                    name: drm.name.to_vec(),
                    date: drm.date.to_vec(),
                    desc: drm.desc.to_vec(),
                },
                character_minors: self.character_minors.into_owned(),
            }
        }
    }

    impl<B: AsRef<[u8]>> Called<B> {
        #[must_use]
        pub fn into_owned(self) -> Called<Vec<u8>> {
            Called {
                result: self.result.map(|segments| segments.as_ref().to_vec()),
                args: self.args.as_ref().to_vec(),
            }
        }
    }
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct LenBody {
    len: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct OffsetBody {
    offset: u64,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct FileMappedBody {
    offset: u64,
    writable: u32,
    reserved: u32,
}

impl FileMappedBody {
    fn read<B>(payload: &mut Payload<'_>) -> Result<Reply<B>, WireError> {
        let body: FileMappedBody = payload.head()?;
        let writable = match (body.writable, body.reserved) {
            (0, 0) => false,
            (1, 0) => true,
            _ => return Err(WireError::Malformed),
        };
        Ok(Reply::FileMapped {
            offset: body.offset,
            writable,
        })
    }
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct DisplayBufferExportedBody {
    size: u64,
    token: DisplayToken,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct DisplayTokenBody {
    token: DisplayToken,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct IdentityBody {
    version: u32,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct DeviceBody {
    major: i32,
    minor: i32,
    patch: i32,
    name_len: u32,
    date_len: u32,
    desc_len: u32,
    character_minors_len: u32,
    pci_config: PciConfigHeader,
}

impl<B: AsRef<[u8]>> DeviceIdentity<B> {
    pub(crate) fn body(&self) -> Result<(DeviceBody, [&[u8]; 4]), OutOfMemory> {
        let drm = &self.drm;
        let parts = [
            drm.name.as_ref(),
            drm.date.as_ref(),
            drm.desc.as_ref(),
            self.character_minors.bytes(),
        ];
        let body = DeviceBody {
            major: drm.major,
            minor: drm.minor,
            patch: drm.patch,
            name_len: len32(parts[0].len())?,
            date_len: len32(parts[1].len())?,
            desc_len: len32(parts[2].len())?,
            character_minors_len: len32(parts[3].len())?,
            pci_config: self.pci_config,
        };
        Ok((body, parts))
    }
}

impl<'a> DeviceIdentity<&'a mut [u8]> {
    pub(crate) fn read(payload: &mut Payload<'a>) -> Result<Self, WireError> {
        let body: DeviceBody = payload.head()?;
        Ok(DeviceIdentity {
            pci_config: body.pci_config,
            drm: DrmVersion {
                major: body.major,
                minor: body.minor,
                patch: body.patch,
                name: payload.bytes(body.name_len as usize)?,
                date: payload.bytes(body.date_len as usize)?,
                desc: payload.bytes(body.desc_len as usize)?,
            },
            character_minors: CharacterMinors::new(
                payload.bytes(body.character_minors_len as usize)?,
            )?,
        })
    }
}

impl<B: AsRef<[u8]>> Reply<B> {
    /// # Errors
    ///
    /// Fails without memory in `out`.
    pub fn encode(&self, request: RequestId, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        match self {
            Reply::Identity(identity) => {
                let head = IdentityBody {
                    version: identity.version,
                };
                let (body, [name, date, desc, minors]) = identity.device.body()?;
                let parts = [head.as_bytes(), body.as_bytes(), name, date, desc, minors];
                encode(out, Kind::Identity, request, &parts)
            }
            Reply::SessionOpened { session } => {
                let body = SessionBody { session: session.0 };
                encode(out, Kind::SessionOpened, request, &[body.as_bytes()])
            }
            Reply::SessionClosed => encode(out, Kind::SessionClosed, request, &[]),
            Reply::Called(executed) => executed.encode(Kind::Called, request, out),
            Reply::Mapped { offset } => {
                let body = OffsetBody { offset: *offset };
                encode(out, Kind::Mapped, request, &[body.as_bytes()])
            }
            Reply::FileMapped { offset, writable } => {
                let body = FileMappedBody {
                    offset: *offset,
                    writable: u32::from(*writable),
                    reserved: 0,
                };
                encode(out, Kind::FileMapped, request, &[body.as_bytes()])
            }
            Reply::Released => encode(out, Kind::Released, request, &[]),
            Reply::Done => encode(out, Kind::SessionDone, request, &[]),
            Reply::Held => encode(out, Kind::Held, request, &[]),
            Reply::Imported { object } => encode_object(*object, Kind::Imported, request, out),
            Reply::DisplayBufferExported { token, size } => {
                let body = DisplayBufferExportedBody {
                    size: *size,
                    token: *token,
                };
                encode(
                    out,
                    Kind::DisplayBufferExported,
                    request,
                    &[body.as_bytes()],
                )
            }
            Reply::DisplayTimelineExported { token } => {
                let body = DisplayTokenBody { token: *token };
                encode(
                    out,
                    Kind::DisplayTimelineExported,
                    request,
                    &[body.as_bytes()],
                )
            }
            Reply::DefaultBindQueue { queue } => {
                encode_queue(*queue, Kind::DefaultBindQueueId, request, out)
            }
            Reply::Failed(errno) => failed(*errno, request, out),
            Reply::TooShort { needed } => {
                let body = LenBody { len: *needed };
                encode(out, Kind::TooShort, request, &[body.as_bytes()])
            }
        }
    }
}

pub(crate) fn failed(
    errno: Errno,
    request: RequestId,
    out: &mut impl Buffer,
) -> Result<(), OutOfMemory> {
    let body = ErrnoBody { errno: errno.get() };
    encode(out, Kind::Failed, request, &[body.as_bytes()])
}

impl<'a> Reply<&'a mut [u8]> {
    /// # Errors
    ///
    /// Fails when the frame is not a reply of this protocol.
    pub fn decode(frame: &'a mut [u8]) -> Result<(RequestId, Self), WireError> {
        let (header, mut payload) = split(frame)?;
        let reply = match Kind::of(header.kind)? {
            Kind::Identity => {
                let head: IdentityBody = payload.head()?;
                Reply::Identity(Identity {
                    version: head.version,
                    device: DeviceIdentity::read(&mut payload)?,
                })
            }
            Kind::SessionOpened => Reply::SessionOpened {
                session: SessionId(payload.head::<SessionBody>()?.session),
            },
            Kind::SessionClosed => Reply::SessionClosed,
            Kind::Called => Reply::Called(Executed::read(&mut payload)?),
            Kind::Mapped => Reply::Mapped {
                offset: payload.head::<OffsetBody>()?.offset,
            },
            Kind::FileMapped => FileMappedBody::read(&mut payload)?,
            Kind::Released => Reply::Released,
            Kind::SessionDone => Reply::Done,
            Kind::Held => Reply::Held,
            Kind::Imported => Reply::Imported {
                object: read_object(&mut payload)?,
            },
            Kind::DisplayBufferExported => {
                let body: DisplayBufferExportedBody = payload.head()?;
                Reply::DisplayBufferExported {
                    token: read_display_token(body.token)?,
                    size: body.size,
                }
            }
            Kind::DisplayTimelineExported => {
                let body: DisplayTokenBody = payload.head()?;
                Reply::DisplayTimelineExported {
                    token: read_display_token(body.token)?,
                }
            }
            Kind::DefaultBindQueueId => Reply::DefaultBindQueue {
                queue: read_queue(&mut payload)?,
            },
            Kind::Failed => Reply::Failed(userspace_errno(payload.head::<ErrnoBody>()?.errno)?),
            Kind::TooShort => Reply::TooShort {
                needed: payload.head::<LenBody>()?.len,
            },
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        payload.end()?;
        Ok((RequestId(header.request), reply))
    }

    /// # Errors
    ///
    /// Fails when the frame is not a reply of this protocol, or belongs to another request.
    pub fn decode_for(frame: &'a mut [u8], request: RequestId) -> Result<Self, WireError> {
        match Reply::decode(frame)? {
            (replied, reply) if replied == request => Ok(reply),
            (replied, _) => Err(WireError::OtherRequest(replied)),
        }
    }
}

#[cfg(test)]
mod tests;
