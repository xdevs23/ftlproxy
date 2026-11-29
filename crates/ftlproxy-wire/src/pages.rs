// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Page lists: the guest pages that the names of a call refer to, one entry per name that has
//! pages, in the order of the walk.

use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::frame::Payload;
use crate::{Buffer, OutOfMemory, WireError};

/// The bytes of a page of guest RAM, of which every run has whole ones. The guest protocol takes
/// guests whose pages have this size.
pub const PAGE_SIZE: usize = 4096;

/// Guest-physical memory that one run of pages takes, in bytes: whole pages from `addr` on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable)]
#[repr(C)]
pub struct PageRun {
    /// The guest-physical address of the first page.
    pub addr: u64,
    /// The length.
    pub len: u64,
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct EntryHead {
    runs: u32,
    reserved: u32,
}

/// # Errors
///
/// Fails without memory in `list`.
pub fn push(list: &mut impl Buffer, runs: &[PageRun]) -> Result<(), OutOfMemory> {
    let head = EntryHead {
        runs: u32::try_from(runs.len()).map_err(|_| OutOfMemory)?,
        reserved: 0,
    };
    list.append(head.as_bytes())?;
    list.append(runs.as_bytes())
}

/// The entries of a list, in order, each as the runs it has.
pub struct Entries<'a>(Payload<'a>);

impl<'a> Entries<'a> {
    /// The entries of the list `list`.
    pub fn new(list: &'a mut [u8]) -> Entries<'a> {
        Entries(Payload(list))
    }

    fn entry(&mut self) -> Result<Runs<'a>, WireError> {
        let head: EntryHead = self.0.head()?;
        if head.reserved != 0 {
            return Err(WireError::Malformed);
        }
        let len = (head.runs as usize)
            .checked_mul(size_of::<PageRun>())
            .ok_or(WireError::Truncated)?;
        Ok(Runs(self.0.bytes(len)?))
    }
}

impl<'a> Iterator for Entries<'a> {
    type Item = Result<Runs<'a>, WireError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.0.is_empty() {
            return None;
        }
        Some(self.entry())
    }
}

/// The runs of one entry, in order. The bytes of a frame need not be aligned for them.
pub struct Runs<'a>(&'a [u8]);

impl Iterator for Runs<'_> {
    type Item = PageRun;

    fn next(&mut self) -> Option<PageRun> {
        let (run, rest) = PageRun::read_from_prefix(self.0).ok()?;
        self.0 = rest;
        Some(run)
    }
}

#[cfg(test)]
mod tests;
