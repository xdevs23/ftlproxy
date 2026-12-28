// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::frame::{encode, split};
use crate::message::Kind;
use crate::session_file::SessionFileBody;
use crate::{Buffer, ClientToken, OutOfMemory, RequestId, SessionFile, WireError};
#[cfg(doc)]
use crate::{ControlReply, Reply};

/// The first frame of a session stream: opens a session on a host file for the client whose control
/// stream got the token. The reply is a [`Reply::SessionOpened`], or a [`Reply::Failed`] with
/// `EACCES` for a token that no open control stream got in its [`ControlReply::Device`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionOpen {
    /// The token of the client.
    pub client: ClientToken,
    /// The host file of the session.
    pub file: SessionFile,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct ClientBody {
    pub(crate) client: u64,
}

impl SessionOpen {
    /// # Errors
    ///
    /// Fails without memory in `out`.
    pub fn encode(&self, request: RequestId, out: &mut impl Buffer) -> Result<(), OutOfMemory> {
        let body = ClientBody {
            client: self.client.0,
        };
        let file = SessionFileBody::from(self.file);
        encode(
            out,
            Kind::OpenSessionStream,
            request,
            &[body.as_bytes(), file.as_bytes()],
        )
    }

    /// # Errors
    ///
    /// Fails when the frame is not the opening frame of a session stream.
    pub fn decode(frame: &mut [u8]) -> Result<(RequestId, SessionOpen), WireError> {
        let (header, mut payload) = split(frame)?;
        let open = match Kind::of(header.kind)? {
            Kind::OpenSessionStream => SessionOpen {
                client: ClientToken(payload.head::<ClientBody>()?.client),
                file: payload.head::<SessionFileBody>()?.try_into()?,
            },
            other => return Err(WireError::UnexpectedKind(other as u16)),
        };
        payload.end()?;
        Ok((RequestId(header.request), open))
    }
}

#[cfg(test)]
mod tests;
