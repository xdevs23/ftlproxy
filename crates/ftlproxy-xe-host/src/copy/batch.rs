// SPDX-License-Identifier: GPL-3.0-only

use std::num::{NonZeroU16, NonZeroU64};
use std::ops::Range as Span;

use super::{BATCH_ALIGN, COMMANDS_PER_COPY, CopyError, END, MEM_COPY_DWORDS, STAGING_LEN};
use crate::commands::{MEM_COPY_PAGE, MemCopy};
use crate::quirk::MemCopyFacts;

pub(super) struct Staged {
    pub(super) part: usize,
    pub(super) offset: usize,
    pub(super) run: Span<usize>,
}

#[derive(Clone, Copy)]
pub(super) struct Filled<'a> {
    pub(super) at: usize,
    pub(super) bytes: &'a [u8],
}

pub(super) struct Chunk<T> {
    pub(super) batch: Batch,
    pub(super) data: u64,
    pub(super) copies: Vec<T>,
}

impl<T> Chunk<T> {
    pub(super) fn new(mem_copy: MemCopyFacts) -> Chunk<T> {
        Chunk {
            batch: Batch::new(mem_copy),
            data: 0,
            copies: Vec::new(),
        }
    }

    pub(super) fn fits(&self, end: u64) -> bool {
        let more = COMMANDS_PER_COPY * MEM_COPY_DWORDS + END.len() as u64;
        let dwords = self.batch.dwords.len() as u64 + more;
        end.next_multiple_of(BATCH_ALIGN) + 4 * dwords <= STAGING_LEN
    }

    pub(super) fn push(
        &mut self,
        src: u64,
        dst: u64,
        staged: Span<u64>,
        copy: T,
    ) -> Result<(), CopyError> {
        self.batch.copy(src, dst, staged.end - staged.start)?;
        self.copies
            .try_reserve(1)
            .map_err(|_| CopyError::OutOfMemory)?;
        self.copies.push(copy);
        self.data = staged.end;
        Ok(())
    }
}

pub(super) struct Batch {
    mem_copy: MemCopyFacts,
    dwords: Vec<u32>,
}

impl Batch {
    pub(super) fn new(mem_copy: MemCopyFacts) -> Batch {
        Batch {
            mem_copy,
            dwords: Vec::new(),
        }
    }

    pub(super) fn copy(
        &mut self,
        mut src: u64,
        mut dst: u64,
        mut len: u64,
    ) -> Result<(), CopyError> {
        let aligned = src % MEM_COPY_PAGE == dst % MEM_COPY_PAGE;
        while let Some(left) = NonZeroU64::new(len) {
            let to_page = NonZeroU64::new((MEM_COPY_PAGE - dst % MEM_COPY_PAGE) % MEM_COPY_PAGE);
            let pages =
                NonZeroU64::new(len / MEM_COPY_PAGE).filter(|_| aligned && to_page.is_none());
            let (copy, copied) = if let Some(pages) = pages {
                let pages = width(pages);
                let copied = u64::from(pages.get()) * MEM_COPY_PAGE;
                (MemCopy::Pages { src, dst, pages }, copied)
            } else {
                let bytes = match to_page {
                    Some(to_page) if aligned => left.min(to_page),
                    _ => left,
                };
                let len = width(bytes);
                (MemCopy::Bytes { src, dst, len }, u64::from(len.get()))
            };
            let command = copy.dwords(self.mem_copy);
            self.dwords
                .try_reserve(command.len())
                .map_err(|_| CopyError::OutOfMemory)?;
            self.dwords.extend_from_slice(&command);
            (src, dst, len) = (src + copied, dst + copied, len - copied);
        }
        Ok(())
    }

    pub(super) fn end(mut self) -> Result<Vec<u32>, CopyError> {
        self.dwords
            .try_reserve(END.len())
            .map_err(|_| CopyError::OutOfMemory)?;
        let end = if self.dwords.len() % 2 == 1 {
            &END[..1]
        } else {
            &END[..]
        };
        self.dwords.extend_from_slice(end);
        Ok(self.dwords)
    }
}

fn width(units: NonZeroU64) -> NonZeroU16 {
    NonZeroU16::try_from(units).unwrap_or(NonZeroU16::MAX)
}
