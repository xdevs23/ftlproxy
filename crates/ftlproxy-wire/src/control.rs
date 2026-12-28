// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::frame::{encode, split};
use crate::message::{DeviceIdentity, ErrnoBody, Kind, VersionBody, failed, userspace_errno};
use crate::session::{ClientBody, ExportId, ExportIdBody};
#[cfg(doc)]
use crate::session::{SessionOpen, SessionRequest};
use crate::{Buffer, Errno, OutOfMemory, RequestId, WireError};

/// The version of the executor protocol. Both ends of a stream must use the same one.
pub const EXECUTOR_PROTOCOL_VERSION: u32 = 9;

/// The token of a client of the host service, which its control stream gets: its session streams
/// present it in their [`SessionOpen`], and the exports that they make belong to the client
/// until its control stream ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClientToken(pub u64);

/// A request on the control stream. Every request gets exactly one [`ControlReply`].
#[derive(Debug, PartialEq, Eq)]
pub enum ControlRequest {
    /// Opens the control stream. The reply is a [`ControlReply::Device`], or a
    /// [`ControlReply::Failed`] with `EPROTO` when the host service uses another version.
    Hello {
        /// The executor protocol version of the executor.
        version: u32,
    },
    /// Asks the host service for its status. The reply is a [`ControlReply::Status`].
    Status,
    /// Releases an export that a session of the client made with a
    /// [`SessionRequest::Export`]. The reply is a [`ControlReply::Released`]. An export that the
    /// client does not have fails the request with `ENOENT`.
    ReleaseExport(ExportId),
}

/// The reply to a [`ControlRequest`].
#[derive(Debug, PartialEq, Eq)]
pub enum ControlReply<B> {
    /// The device of the host service, and the token of the client of the control stream.
    Device {
        /// The token of the client.
        client: ClientToken,
        /// The device.
        device: DeviceIdentity<B>,
    },
    /// The export is released.
    Released,
    /// The state of the host service.
    Status(Status),
    /// The request could not run.
    Failed(Errno),
}

/// The state of the host service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// The version of the host service.
    pub version: u32,
    /// The sessions that are open.
    pub sessions: u32,
    /// The state of the device.
    pub health: Health,
}

/// The state of a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Health {
    /// The device runs calls.
    Ok = 0,
    /// The device is gone or wedged, and fails every call.
    Lost = 1,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct StatusBody {
    version: u32,
    sessions: u32,
    health: u32,
}

impl ControlRequest {
    /// # Errors
    ///
    /// Fails without memory in `out`.
    pub fn encode(&self, request: RequestId, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        match self {
            ControlRequest::Hello { version } => {
                let body = VersionBody { version: *version };
                encode(out, Kind::ControlHello, request, &[body.as_bytes()])
            }
            ControlRequest::Status => encode(out, Kind::Status, request, &[]),
            ControlRequest::ReleaseExport(export) => {
                let body = ExportIdBody { export: export.0 };
                encode(out, Kind::ReleaseExport, request, &[body.as_bytes()])
            }
        }
    }

    /// # Errors
    ///
    /// Fails when the frame is not a request of this protocol.
    pub fn decode(frame: &mut [u8]) -> Result<(RequestId, Self), WireError> {
        let (header, mut payload) = split(frame)?;
        let request = match Kind::of(header.kind)? {
            Kind::ControlHello => ControlRequest::Hello {
                version: payload.head::<VersionBody>()?.version,
            },
            Kind::Status => ControlRequest::Status,
            Kind::ReleaseExport => {
                ControlRequest::ReleaseExport(ExportId(payload.head::<ExportIdBody>()?.export))
            }
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        payload.end()?;
        Ok((RequestId(header.request), request))
    }
}

impl<B: AsRef<[u8]>> ControlReply<B> {
    /// # Errors
    ///
    /// Fails without memory in `out`.
    pub fn encode(&self, request: RequestId, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        match self {
            ControlReply::Device { client, device } => {
                let head = ClientBody { client: client.0 };
                let (body, [name, date, desc, minors]) = device.body()?;
                let parts = [head.as_bytes(), body.as_bytes(), name, date, desc, minors];
                encode(out, Kind::Device, request, &parts)
            }
            ControlReply::Released => encode(out, Kind::Released, request, &[]),
            ControlReply::Status(status) => {
                let body = StatusBody {
                    version: status.version,
                    sessions: status.sessions,
                    health: status.health as u32,
                };
                encode(out, Kind::StatusReport, request, &[body.as_bytes()])
            }
            ControlReply::Failed(errno) => failed(*errno, request, out),
        }
    }
}

impl<'a> ControlReply<&'a mut [u8]> {
    /// # Errors
    ///
    /// Fails when the frame is not a request of this protocol.
    pub fn decode(frame: &'a mut [u8]) -> Result<(RequestId, Self), WireError> {
        let (header, mut payload) = split(frame)?;
        let reply = match Kind::of(header.kind)? {
            Kind::Device => ControlReply::Device {
                client: ClientToken(payload.head::<ClientBody>()?.client),
                device: DeviceIdentity::read(&mut payload)?,
            },
            Kind::Released => ControlReply::Released,
            Kind::StatusReport => {
                let body: StatusBody = payload.head()?;
                let health = match body.health {
                    0 => Health::Ok,
                    1 => Health::Lost,
                    _ => return Err(WireError::Malformed),
                };
                ControlReply::Status(Status {
                    version: body.version,
                    sessions: body.sessions,
                    health,
                })
            }
            Kind::Failed => {
                ControlReply::Failed(userspace_errno(payload.head::<ErrnoBody>()?.errno)?)
            }
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        payload.end()?;
        Ok((RequestId(header.request), reply))
    }
}

#[cfg(test)]
mod tests;
