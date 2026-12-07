// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::mem;

use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::message::Kind;
use crate::{Buffer, OutOfMemory, RequestId, WireError};

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub(crate) struct Header {
    pub(crate) kind: u16,
    reserved: u16,
    length: u32,
    pub(crate) request: u64,
}

/// The length of a frame header.
pub const HEADER_LEN: usize = size_of::<Header>();

/// # Errors
///
/// Fails when `header` is shorter than a frame header.
pub fn frame_len(header: &[u8]) -> Result<usize, WireError> {
    let (header, _) = Header::read_from_prefix(header).map_err(|_| WireError::Truncated)?;
    Ok(HEADER_LEN + header.length as usize)
}

/// # Errors
///
/// Fails when `header` is shorter than a frame header.
pub fn frame_request(header: &[u8]) -> Result<RequestId, WireError> {
    let (header, _) = Header::read_from_prefix(header).map_err(|_| WireError::Truncated)?;
    Ok(RequestId(header.request))
}

pub(crate) fn encode(
    out: &mut impl Buffer,
    kind: Kind,
    request: RequestId,
    parts: &[&[u8]],
) -> Result<(), OutOfMemory> {
    let length = parts
        .iter()
        .try_fold(0, |length: usize, part| length.checked_add(part.len()))
        .ok_or(OutOfMemory)?;
    let header = Header {
        kind: kind as u16,
        reserved: 0,
        length: len32(length)?,
        request: request.0,
    };
    out.append(header.as_bytes())?;
    for part in parts {
        out.append(part)?;
    }
    Ok(())
}

pub(crate) fn len32(len: usize) -> Result<u32, OutOfMemory> {
    u32::try_from(len).map_err(|_| OutOfMemory)
}

pub(crate) fn split(frame: &mut [u8]) -> Result<(Header, Payload<'_>), WireError> {
    let (header, payload) = frame
        .split_at_mut_checked(HEADER_LEN)
        .ok_or(WireError::Truncated)?;
    let header = Header::read_from_bytes(header).map_err(|_| WireError::Truncated)?;
    if header.reserved != 0 {
        return Err(WireError::Malformed);
    }
    match payload.len().cmp(&(header.length as usize)) {
        core::cmp::Ordering::Less => Err(WireError::Truncated),
        core::cmp::Ordering::Greater => Err(WireError::Trailing),
        core::cmp::Ordering::Equal => Ok((header, Payload(payload))),
    }
}

pub(crate) struct Payload<'a>(pub(crate) &'a mut [u8]);

impl<'a> Payload<'a> {
    pub(crate) fn bytes(&mut self, len: usize) -> Result<&'a mut [u8], WireError> {
        let (bytes, rest) = mem::take(&mut self.0)
            .split_at_mut_checked(len)
            .ok_or(WireError::Truncated)?;
        self.0 = rest;
        Ok(bytes)
    }

    pub(crate) fn head<H: FromBytes>(&mut self) -> Result<H, WireError> {
        H::read_from_bytes(self.bytes(size_of::<H>())?).map_err(|_| WireError::Truncated)
    }

    pub(crate) fn rest(&mut self) -> &'a mut [u8] {
        mem::take(&mut self.0)
    }

    pub(crate) fn end(self) -> Result<(), WireError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(WireError::Trailing)
        }
    }
}

#[cfg(test)]
mod tests;
