// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU16;

use crate::quirk::MemCopyFacts;

pub const MI_NOOP: u32 = 0;

pub const MI_BATCH_BUFFER_END: u32 = 0xA << 23;

pub const MI_STORE_DATA_IMM: u32 = (0x20 << 23) | 2;

#[must_use]
pub fn store_data_imm(address: u64, value: u32) -> [u32; 4] {
    let [low, high] = halves(address);
    [MI_STORE_DATA_IMM, low, high, value]
}

pub const MEM_COPY: u32 = (2 << 29) | (0x5a << 22) | 8;

pub const MEM_COPY_PAGE_MODE: u32 = 1 << 19;

pub const MEM_COPY_PAGE: u64 = 256;

pub(crate) const MEM_COPY_PITCH: u64 = 4096;

pub(crate) const MEM_COPY_MAX_WIDTH: u64 = 0xffff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemCopy {
    Pages {
        src: u64,
        dst: u64,
        pages: NonZeroU16,
    },
    Bytes {
        src: u64,
        dst: u64,
        len: NonZeroU16,
    },
}

impl MemCopy {
    #[must_use]
    pub(crate) fn dwords(self, facts: MemCopyFacts) -> [u32; 10] {
        let (mode, src, dst, width, len, pitch) = match self {
            MemCopy::Pages { src, dst, pages } => {
                let len = u64::from(pages.get()) * MEM_COPY_PAGE;
                let pitch = if len.is_multiple_of(MEM_COPY_PITCH) {
                    MEM_COPY_PITCH
                } else {
                    MEM_COPY_PAGE
                };
                (MEM_COPY_PAGE_MODE, src, dst, pages.get(), len, pitch)
            }
            MemCopy::Bytes { src, dst, len } => (0, src, dst, len.get(), u64::from(len.get()), 1),
        };
        let [height, pitch] = [len / pitch, pitch].map(|value| low_half(value - 1));
        let [src_low, src_high] = halves(src);
        let [dst_low, dst_high] = halves(dst);
        let mocs = (facts.uncached_mocs << 28) | (facts.uncached_mocs << 3);
        [
            MEM_COPY | mode,
            u32::from(width - 1),
            height,
            pitch,
            pitch,
            src_low,
            src_high,
            dst_low,
            dst_high,
            mocs,
        ]
    }
}

fn halves(value: u64) -> [u32; 2] {
    let halves: [[u8; 4]; 2] = zerocopy::transmute!(value.to_le_bytes());
    halves.map(u32::from_le_bytes)
}

fn low_half(value: u64) -> u32 {
    let [low, _] = halves(value);
    low
}

#[cfg(test)]
mod tests;
