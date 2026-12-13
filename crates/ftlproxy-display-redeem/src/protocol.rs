// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_display_uapi::DisplayToken;

pub const PROTOCOL_VERSION: u8 = 1;

pub(crate) const REQUEST_LEN: usize = 20;
pub(crate) const REPLY_LEN: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Op {
    RedeemDmabuf = 1,
    RedeemSyncobj = 2,
}

impl Op {
    fn from_raw(raw: u8) -> Option<Op> {
        match raw {
            1 => Some(Op::RedeemDmabuf),
            2 => Some(Op::RedeemSyncobj),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecodeError {
    WrongLength,
    UnsupportedVersion,
    UnknownOp,
    NonZeroReserved,
    ZeroToken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) op: Op,
    pub(crate) token: DisplayToken,
}

impl Request {
    pub(crate) fn encode(self) -> [u8; REQUEST_LEN] {
        let mut frame = [0u8; REQUEST_LEN];
        frame[0] = PROTOCOL_VERSION;
        frame[1] = self.op as u8;
        frame[2] = 0;
        frame[3] = 0;
        frame[4..REQUEST_LEN].copy_from_slice(&self.token.0);
        frame
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Request, DecodeError> {
        if bytes.len() != REQUEST_LEN {
            return Err(DecodeError::WrongLength);
        }
        if bytes[0] != PROTOCOL_VERSION {
            return Err(DecodeError::UnsupportedVersion);
        }
        if bytes[2] != 0 || bytes[3] != 0 {
            return Err(DecodeError::NonZeroReserved);
        }
        let op = Op::from_raw(bytes[1]).ok_or(DecodeError::UnknownOp)?;
        let mut raw = [0u8; DisplayToken::LEN];
        raw.copy_from_slice(&bytes[4..REQUEST_LEN]);
        let token = DisplayToken(raw);
        if token.is_zero() {
            return Err(DecodeError::ZeroToken);
        }
        Ok(Request { op, token })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    pub(crate) status: u32,
    pub(crate) size: u64,
}

impl Reply {
    pub(crate) fn encode(self) -> [u8; REPLY_LEN] {
        let mut frame = [0u8; REPLY_LEN];
        frame[0..4].copy_from_slice(&self.status.to_le_bytes());
        frame[4..8].copy_from_slice(&0u32.to_le_bytes());
        frame[8..16].copy_from_slice(&self.size.to_le_bytes());
        frame
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Reply> {
        if bytes.len() != REPLY_LEN {
            return None;
        }
        let status = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let flags = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if flags != 0 {
            return None;
        }
        let size = u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]);
        Some(Reply { status, size })
    }
}
