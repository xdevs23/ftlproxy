// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::frame::encode;
use crate::message::Kind;
use crate::{Buffer, OutOfMemory, RequestId, WireError};

/// The host file that a session runs its calls on: the render node of the device, or one of the
/// character devices that the vendor of the device presents besides it, by its index among them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionFile {
    /// The render node.
    Render,
    /// The character device at this index among those of the vendor.
    Character(u8),
}

/// A [`SessionFile`] on the wire: 0 for the render node, and one more than its index for a
/// character device.
#[derive(Clone, Copy, FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct SessionFileBody {
    file: u32,
}

impl From<SessionFile> for SessionFileBody {
    fn from(file: SessionFile) -> Self {
        let file = match file {
            SessionFile::Render => 0,
            SessionFile::Character(index) => u32::from(index) + 1,
        };
        SessionFileBody { file }
    }
}

impl TryFrom<SessionFileBody> for SessionFile {
    type Error = WireError;

    fn try_from(body: SessionFileBody) -> Result<Self, WireError> {
        match body.file.checked_sub(1) {
            None => Ok(SessionFile::Render),
            Some(index) => u8::try_from(index)
                .map(SessionFile::Character)
                .map_err(|_| WireError::Malformed),
        }
    }
}

impl SessionFile {
    pub(crate) fn encode(
        self,
        kind: Kind,
        request: RequestId,
        out: &mut impl Buffer,
    ) -> Result<(), OutOfMemory> {
        encode(
            out,
            kind,
            request,
            &[SessionFileBody::from(self).as_bytes()],
        )
    }
}

#[cfg(test)]
mod tests;
