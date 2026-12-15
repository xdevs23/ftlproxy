// SPDX-License-Identifier: GPL-3.0-only

use super::CopyError;

// Linux `drivers/gpu/drm/amd/amdgpu/sdma_v{2_4,3_0,4_0,5_0,5_2,6_0,7_0}.c` and
// `sdma_v6_0_0_pkt_open.h`, and Mesa `src/amd/common/ac_cmdbuf_sdma.c`, checked 2026-12-15:
// SDMA NOP (1 dword) and COPY_LINEAR (7 dwords, CPV = 0) packet headers shared across SDMA v2
// through v7.
const SDMA_OP_NOP: u32 = 0;
const SDMA_OP_COPY: u32 = 1;
const SDMA_SUBOP_COPY_LINEAR: u32 = 0;
const COPY_LINEAR_HEADER: u32 = SDMA_OP_COPY | (SDMA_SUBOP_COPY_LINEAR << 8);
pub(super) const COPY_LINEAR_DWORDS: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SdmaSpec {
    pub(super) count_minus_one: bool,
    pub(super) max_bytes_per_packet: u64,
    pub(super) nop_between_copies: bool,
    pub(super) ib_size_align: u64,
    pub(super) ib_region_len: u64,
}

pub(super) struct SdmaIb {
    spec: SdmaSpec,
    dwords: Vec<u32>,
}

impl SdmaIb {
    pub(super) fn new(spec: SdmaSpec) -> SdmaIb {
        SdmaIb {
            spec,
            dwords: Vec::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.dwords.is_empty()
    }

    pub(super) fn can_fit(&self, src_va: u64, dst_va: u64, len: u64) -> bool {
        let Some(align_dwords) = usize::try_from(self.spec.ib_size_align / 4).ok() else {
            return false;
        };
        let Some(added) = self.dwords_for_copy(src_va, dst_va, len) else {
            return false;
        };
        let Some(raw) = self.dwords.len().checked_add(added) else {
            return false;
        };
        let min_dwords = raw.max(1);
        let Some(padded) = min_dwords.checked_next_multiple_of(align_dwords) else {
            return false;
        };
        u64::try_from(padded)
            .ok()
            .and_then(|dwords| dwords.checked_mul(4))
            .is_some_and(|bytes| bytes <= self.spec.ib_region_len)
    }

    pub(super) fn push_copy(
        &mut self,
        mut src_va: u64,
        mut dst_va: u64,
        mut remaining: u64,
    ) -> Result<(), CopyError> {
        let per_packet = COPY_LINEAR_DWORDS + usize::from(self.spec.nop_between_copies);
        while remaining > 0 {
            let chunk = next_chunk_len(self.spec.max_bytes_per_packet, src_va, dst_va, remaining);
            let encoded_count = if self.spec.count_minus_one {
                chunk - 1
            } else {
                chunk
            };
            let count = u32::try_from(encoded_count).map_err(|_| CopyError::InvalidRange)?;
            let (src_lo, src_hi) = split_u64(src_va);
            let (dst_lo, dst_hi) = split_u64(dst_va);
            self.dwords
                .try_reserve(per_packet)
                .map_err(|_| CopyError::OutOfMemory)?;
            self.dwords.extend_from_slice(&[
                COPY_LINEAR_HEADER,
                count,
                0,
                src_lo,
                src_hi,
                dst_lo,
                dst_hi,
            ]);
            if self.spec.nop_between_copies {
                self.dwords.push(SDMA_OP_NOP);
            }
            src_va = src_va.checked_add(chunk).ok_or(CopyError::OutOfVaSpace)?;
            dst_va = dst_va.checked_add(chunk).ok_or(CopyError::OutOfVaSpace)?;
            remaining -= chunk;
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Vec<u32>, CopyError> {
        let align_dwords =
            usize::try_from(self.spec.ib_size_align / 4).map_err(|_| CopyError::IbOverflow)?;
        if self.dwords.is_empty() {
            self.dwords
                .try_reserve(1)
                .map_err(|_| CopyError::OutOfMemory)?;
            self.dwords.push(SDMA_OP_NOP);
        }
        let target = self
            .dwords
            .len()
            .checked_next_multiple_of(align_dwords)
            .ok_or(CopyError::IbOverflow)?;
        let pad = target - self.dwords.len();
        self.dwords
            .try_reserve(pad)
            .map_err(|_| CopyError::OutOfMemory)?;
        self.dwords.resize(target, SDMA_OP_NOP);
        let total_bytes = u64::try_from(self.dwords.len())
            .ok()
            .and_then(|dwords| dwords.checked_mul(4))
            .ok_or(CopyError::IbOverflow)?;
        if total_bytes > self.spec.ib_region_len {
            return Err(CopyError::IbOverflow);
        }
        Ok(self.dwords)
    }

    fn dwords_for_copy(
        &self,
        mut src_va: u64,
        mut dst_va: u64,
        mut remaining: u64,
    ) -> Option<usize> {
        let per_packet = COPY_LINEAR_DWORDS + usize::from(self.spec.nop_between_copies);
        let mut total = 0usize;
        while remaining > 0 {
            let chunk = next_chunk_len(self.spec.max_bytes_per_packet, src_va, dst_va, remaining);
            total = total.checked_add(per_packet)?;
            src_va = src_va.checked_add(chunk)?;
            dst_va = dst_va.checked_add(chunk)?;
            remaining -= chunk;
        }
        Some(total)
    }
}

fn next_chunk_len(max_bytes_per_packet: u64, src_va: u64, dst_va: u64, remaining: u64) -> u64 {
    let mut chunk = remaining.min(max_bytes_per_packet);
    // Mesa `src/amd/common/ac_cmdbuf_sdma.c` (`ac_emit_sdma_copy_linear`), checked 2026-12-15:
    // keep the bulk packet dword-sized when both endpoints are 4-byte aligned so SDMA runs in
    // fast dword mode and copies the 1..3 tail bytes in a follow-up packet.
    if src_va.is_multiple_of(4) && dst_va.is_multiple_of(4) && chunk > 4 && !chunk.is_multiple_of(4)
    {
        chunk &= !3;
    }
    chunk
}

fn split_u64(value: u64) -> (u32, u32) {
    let bytes = value.to_le_bytes();
    let low = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let high = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    (low, high)
}
