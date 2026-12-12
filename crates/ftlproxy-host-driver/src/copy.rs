// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;

use ftlproxy_wire::Errno;
use ftlproxy_wire::session::SessionVm;

pub trait CopyEngine: Send {
    /// # Errors
    ///
    /// Fails with the step that failed, in which case the bytes of any part may have changed.
    fn read(&mut self, parts: &mut [Part<&mut [u8]>]) -> Result<(), CopyFailure>;

    /// # Errors
    ///
    /// Fails with the step that failed, in which case any of the bytes may have got to their objects.
    fn write(&mut self, parts: &[Part<&[u8]>]) -> Result<(), CopyFailure>;

    fn takes(&self, object: &ObjectHandle) -> bool;

    fn chunk_len(&self) -> u64;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyFailure {
    pub step: &'static str,
    pub errno: Option<Errno>,
}

impl fmt::Display for CopyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the step {} of the copy engine failed", self.step)?;
        match self.errno {
            Some(errno) => write!(f, ": {errno:?}"),
            None => Ok(()),
        }
    }
}

impl Error for CopyFailure {}

#[derive(Clone, Copy, Debug)]
pub struct ObjectHandle {
    pub handle: u32,
    pub size: u64,
    pub vm: Option<SessionVm>,
}

pub struct Part<B> {
    pub object: ObjectHandle,
    pub offset: u64,
    pub bytes: B,
}

impl<B: AsRef<[u8]>> Part<B> {
    #[must_use]
    pub fn end(&self) -> u64 {
        self.offset + self.bytes.as_ref().len() as u64
    }
}
