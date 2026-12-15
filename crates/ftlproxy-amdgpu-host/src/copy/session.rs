// SPDX-License-Identifier: GPL-3.0-only

use std::mem;
use std::ptr;
use std::sync::Arc;

use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure, ObjectHandle, Part};
use ftlproxy_host_driver::{Node, call, syncobj};
use ftlproxy_uapi::narrow_u32;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_CHUNK_ID_BO_HANDLES, AMDGPU_CHUNK_ID_IB, AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL,
    AMDGPU_HW_IP_DMA, DRM_IOCTL_AMDGPU_CS, DrmAmdgpuBoListEntry, DrmAmdgpuBoListIn, DrmAmdgpuCs,
    DrmAmdgpuCsChunk, DrmAmdgpuCsChunkIb, DrmAmdgpuCsChunkSyncobj, DrmAmdgpuCsIn,
};
use ftlproxy_wire::Errno;
use zerocopy::IntoBytes;

use super::CopyError;
use super::device::{CopyCtx, StagingBo, Timeline, VaLayout, query_sdma_device};
use super::ib::{SdmaIb, SdmaSpec};
use super::places::MappedTargets;

struct StagedRead {
    part: usize,
    part_offset: usize,
    staged_at: usize,
    len: usize,
}

#[derive(Clone, Copy)]
struct StagedWrite<'a> {
    staged_at: usize,
    bytes: &'a [u8],
}

struct Chunk<T> {
    ib: SdmaIb,
    cursor: u64,
    copies: Vec<T>,
}

impl<T> Chunk<T> {
    fn new(spec: SdmaSpec) -> Chunk<T> {
        Chunk {
            ib: SdmaIb::new(spec),
            cursor: 0,
            copies: Vec::new(),
        }
    }
}

pub(super) struct CopySession {
    staging: StagingBo,
    timeline: Timeline,
    ctx: CopyCtx,
    copy_node: Arc<dyn Node>,
    session_node: Arc<dyn Node>,
    ring: u32,
    spec: SdmaSpec,
    layout: VaLayout,
    point: u64,
}

impl CopySession {
    pub(super) fn open(session_node: &Arc<dyn Node>) -> Result<Option<CopySession>, CopyError> {
        let Some(device) = query_sdma_device(&**session_node)? else {
            return Ok(None);
        };
        let copy_node = match session_node.reopen() {
            Ok(node) => node,
            Err(Errno::EOPNOTSUPP) => return Ok(None),
            Err(errno) => return Err(CopyError::Reopen(errno)),
        };
        let ctx = CopyCtx::new(&copy_node)?;
        let timeline = Timeline::new(&copy_node)?;
        let staging = StagingBo::new(&copy_node, device.layout)?;
        Ok(Some(CopySession {
            staging,
            timeline,
            ctx,
            copy_node,
            session_node: session_node.clone(),
            ring: device.ring,
            spec: device.spec,
            layout: device.layout,
            point: 0,
        }))
    }

    fn read_parts(&mut self, parts: &mut [Part<&mut [u8]>]) -> Result<(), CopyError> {
        if !validate_parts(parts)? {
            return Ok(());
        }
        let targets = MappedTargets::prepare(
            &*self.session_node,
            &self.copy_node,
            self.layout,
            parts,
            false,
        )?;
        let bo_entries = targets.bo_list_entries(self.staging.handle())?;
        let mut chunk = Chunk::new(self.spec);

        for part_idx in 0..parts.len() {
            let total_len = to_u64(parts[part_idx].bytes.len())?;
            let base_offset = parts[part_idx].offset;
            let mut done = 0u64;
            while done < total_len {
                let remaining = total_len - done;
                let src_va = targets.address(part_idx, base_offset + done)?;
                let mut staged_at = staged_offset(chunk.cursor, src_va);
                let mut piece_len =
                    remaining.min(self.layout.staging_data_len.saturating_sub(staged_at));
                let mut dst_va = self.layout.staging_va + staged_at;
                if piece_len == 0 || !chunk.ib.can_fit(src_va, dst_va, piece_len) {
                    if chunk.copies.is_empty() {
                        return Err(CopyError::IbOverflow);
                    }
                    let full = mem::replace(&mut chunk, Chunk::new(self.spec));
                    self.flush_read(full, parts, &bo_entries)?;
                    staged_at = 0;
                    piece_len = remaining.min(self.layout.staging_data_len);
                    dst_va = self.layout.staging_va;
                    if !chunk.ib.can_fit(src_va, dst_va, piece_len) {
                        return Err(CopyError::IbOverflow);
                    }
                }
                chunk.ib.push_copy(src_va, dst_va, piece_len)?;
                chunk
                    .copies
                    .try_reserve(1)
                    .map_err(|_| CopyError::OutOfMemory)?;
                chunk.copies.push(StagedRead {
                    part: part_idx,
                    part_offset: to_usize(done)?,
                    staged_at: to_usize(staged_at)?,
                    len: to_usize(piece_len)?,
                });
                chunk.cursor = staged_at + piece_len;
                done += piece_len;
            }
        }
        if !chunk.ib.is_empty() {
            self.flush_read(chunk, parts, &bo_entries)?;
        }
        targets.finish()
    }

    fn write_parts(&mut self, parts: &[Part<&[u8]>]) -> Result<(), CopyError> {
        if !validate_parts(parts)? {
            return Ok(());
        }
        let targets = MappedTargets::prepare(
            &*self.session_node,
            &self.copy_node,
            self.layout,
            parts,
            true,
        )?;
        let bo_entries = targets.bo_list_entries(self.staging.handle())?;
        let mut chunk = Chunk::new(self.spec);

        for (part_idx, part) in parts.iter().enumerate() {
            let total_len = to_u64(part.bytes.len())?;
            let mut done = 0u64;
            while done < total_len {
                let remaining = total_len - done;
                let dst_va = targets.address(part_idx, part.offset + done)?;
                let mut staged_at = staged_offset(chunk.cursor, dst_va);
                let mut piece_len =
                    remaining.min(self.layout.staging_data_len.saturating_sub(staged_at));
                let mut src_va = self.layout.staging_va + staged_at;
                if piece_len == 0 || !chunk.ib.can_fit(src_va, dst_va, piece_len) {
                    if chunk.copies.is_empty() {
                        return Err(CopyError::IbOverflow);
                    }
                    let full = mem::replace(&mut chunk, Chunk::new(self.spec));
                    self.flush_write(full, &bo_entries)?;
                    staged_at = 0;
                    piece_len = remaining.min(self.layout.staging_data_len);
                    src_va = self.layout.staging_va;
                    if !chunk.ib.can_fit(src_va, dst_va, piece_len) {
                        return Err(CopyError::IbOverflow);
                    }
                }
                let start = to_usize(done)?;
                let len = to_usize(piece_len)?;
                chunk.ib.push_copy(src_va, dst_va, piece_len)?;
                chunk
                    .copies
                    .try_reserve(1)
                    .map_err(|_| CopyError::OutOfMemory)?;
                chunk.copies.push(StagedWrite {
                    staged_at: to_usize(staged_at)?,
                    bytes: &part.bytes[start..start + len],
                });
                chunk.cursor = staged_at + piece_len;
                done += piece_len;
            }
        }
        if !chunk.ib.is_empty() {
            self.flush_write(chunk, &bo_entries)?;
        }
        targets.finish()
    }

    fn flush_read(
        &mut self,
        chunk: Chunk<StagedRead>,
        parts: &mut [Part<&mut [u8]>],
        bo_entries: &[DrmAmdgpuBoListEntry],
    ) -> Result<(), CopyError> {
        let ib_dwords = chunk.ib.finish()?;
        self.submit_and_wait(&ib_dwords, bo_entries)?;
        for StagedRead {
            part,
            part_offset,
            staged_at,
            len,
        } in chunk.copies
        {
            let dst = &mut parts[part].bytes[part_offset..part_offset + len];
            self.staging
                .mapped()
                .read(staged_at, dst)
                .map_err(CopyError::StagingIo)?;
        }
        Ok(())
    }

    fn flush_write(
        &mut self,
        chunk: Chunk<StagedWrite<'_>>,
        bo_entries: &[DrmAmdgpuBoListEntry],
    ) -> Result<(), CopyError> {
        for &StagedWrite { staged_at, bytes } in &chunk.copies {
            self.staging
                .mapped()
                .write(staged_at, bytes)
                .map_err(CopyError::StagingIo)?;
        }
        let ib_dwords = chunk.ib.finish()?;
        self.submit_and_wait(&ib_dwords, bo_entries)
    }

    fn submit_and_wait(
        &mut self,
        ib_dwords: &[u32],
        bo_entries: &[DrmAmdgpuBoListEntry],
    ) -> Result<(), CopyError> {
        const CS_CHUNKS: usize = 3;
        let ib_bytes_slice = ib_dwords.as_bytes();
        let ib_bytes = u32::try_from(ib_bytes_slice.len()).map_err(|_| CopyError::IbOverflow)?;
        let ib_offset = to_usize(self.layout.staging_data_len)?;
        self.staging
            .mapped()
            .write(ib_offset, ib_bytes_slice)
            .map_err(CopyError::StagingIo)?;

        let next_point = self
            .point
            .checked_add(1)
            .ok_or(CopyError::TimelineOverflow)?;
        let ib_chunk_data = DrmAmdgpuCsChunkIb {
            pad: 0,
            flags: 0,
            va_start: self.layout.staging_va + self.layout.staging_data_len,
            ib_bytes,
            ip_type: AMDGPU_HW_IP_DMA,
            ip_instance: 0,
            ring: self.ring,
        };
        let bo_list_data = DrmAmdgpuBoListIn {
            operation: 0,
            list_handle: 0,
            bo_number: u32::try_from(bo_entries.len()).map_err(|_| CopyError::InvalidRange)?,
            bo_info_size: const { narrow_u32(size_of::<DrmAmdgpuBoListEntry>() as u64) },
            bo_info_ptr: bo_entries.as_ptr().expose_provenance() as u64,
        };
        let syncobj_data = DrmAmdgpuCsChunkSyncobj {
            handle: self.timeline.handle,
            flags: 0,
            point: next_point,
        };

        let chunks: [DrmAmdgpuCsChunk; CS_CHUNKS] = [
            DrmAmdgpuCsChunk {
                chunk_id: AMDGPU_CHUNK_ID_IB,
                length_dw: const { narrow_u32((size_of::<DrmAmdgpuCsChunkIb>() / 4) as u64) },
                chunk_data: ptr::from_ref(&ib_chunk_data).expose_provenance() as u64,
            },
            DrmAmdgpuCsChunk {
                chunk_id: AMDGPU_CHUNK_ID_BO_HANDLES,
                length_dw: const { narrow_u32((size_of::<DrmAmdgpuBoListIn>() / 4) as u64) },
                chunk_data: ptr::from_ref(&bo_list_data).expose_provenance() as u64,
            },
            DrmAmdgpuCsChunk {
                chunk_id: AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL,
                length_dw: const { narrow_u32((size_of::<DrmAmdgpuCsChunkSyncobj>() / 4) as u64) },
                chunk_data: ptr::from_ref(&syncobj_data).expose_provenance() as u64,
            },
        ];
        let chunk_ptrs: [u64; CS_CHUNKS] = [
            ptr::from_ref(&chunks[0]).expose_provenance() as u64,
            ptr::from_ref(&chunks[1]).expose_provenance() as u64,
            ptr::from_ref(&chunks[2]).expose_provenance() as u64,
        ];

        let mut cs = DrmAmdgpuCs::default();
        let cs_in: &mut DrmAmdgpuCsIn = zerocopy::transmute_mut!(&mut cs);
        *cs_in = DrmAmdgpuCsIn {
            ctx_id: self.ctx.id,
            bo_list_handle: 0,
            num_chunks: const { narrow_u32(CS_CHUNKS as u64) },
            flags: 0,
            chunks: chunk_ptrs.as_ptr().expose_provenance() as u64,
        };
        // SAFETY: `DRM_IOCTL_AMDGPU_CS` is the only way to submit SDMA command buffers.
        // `cs_in.chunks` points to `chunk_ptrs`, whose 3 entries point to `chunks`, whose
        // `chunk_data` pointers reference `ib_chunk_data`, `bo_list_data` (pointing to
        // `bo_entries`), and `syncobj_data`. Every backing value stays alive and unmodified until
        // the ioctl returns.
        unsafe { call(&*self.copy_node, DRM_IOCTL_AMDGPU_CS, &mut cs) }
            .map_err(CopyError::Submit)?;

        self.point = next_point;
        syncobj::wait_timeline(&*self.copy_node, self.timeline.handle, self.point)
            .map_err(CopyError::Wait)?;
        self.ctx.query_reset()
    }
}

impl CopyEngine for CopySession {
    fn read(&mut self, parts: &mut [Part<&mut [u8]>]) -> Result<(), CopyFailure> {
        self.read_parts(parts).map_err(CopyFailure::from)
    }

    fn write(&mut self, parts: &[Part<&[u8]>]) -> Result<(), CopyFailure> {
        self.write_parts(parts).map_err(CopyFailure::from)
    }

    fn takes(&self, object: &ObjectHandle) -> bool {
        object.vm.is_none()
    }

    fn chunk_len(&self) -> u64 {
        self.layout.staging_data_len
    }
}

fn validate_parts<B: AsRef<[u8]>>(parts: &[Part<B>]) -> Result<bool, CopyError> {
    let mut any_bytes = false;
    for part in parts {
        let len = to_u64(part.bytes.as_ref().len())?;
        let end = part
            .offset
            .checked_add(len)
            .ok_or(CopyError::InvalidRange)?;
        if end > part.object.size {
            return Err(CopyError::InvalidRange);
        }
        if len > 0 {
            any_bytes = true;
        }
    }
    Ok(any_bytes)
}

fn staged_offset(cursor: u64, target_va: u64) -> u64 {
    if target_va.is_multiple_of(4) {
        cursor.next_multiple_of(4)
    } else {
        cursor
    }
}

fn to_u64(len: usize) -> Result<u64, CopyError> {
    u64::try_from(len).map_err(|_| CopyError::InvalidRange)
}

fn to_usize(offset: u64) -> Result<usize, CopyError> {
    usize::try_from(offset).map_err(|_| CopyError::InvalidRange)
}
