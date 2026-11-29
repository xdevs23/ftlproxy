// SPDX-License-Identifier: GPL-3.0-only

use std::mem;
use std::sync::Arc;

use ftlproxy_core::walk::{Signal, Syncs};
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure, ObjectHandle, Part};
use ftlproxy_host_driver::{Node, call, page_size};
use ftlproxy_uapi::drm::{
    DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT, DrmSyncobjTimelineWait, SYNCOBJ_WAIT_NO_DEADLINE,
};
use ftlproxy_uapi_xe::{DRM_IOCTL_XE_EXEC, DrmXeExec};
use ftlproxy_wire::Errno;
use ftlproxy_wire::span::cut_at_multiples;
use ftlproxy_xe::sync::Sync;
use zerocopy::IntoBytes;

use super::batch::{Chunk, Filled, Staged};
use super::device::{CopyVm, ExecQueue, Timeline, copy_engine};
use super::places::Places;
use super::staging::Staging;
use super::{BATCH_ALIGN, CopyError, PIECE, STAGING_LEN, STAGING_VA};
use crate::bind::{BindReturn, ObjectOp, bind, bind_objects};
use crate::commands::MEM_COPY_PAGE;
use crate::queue;
use crate::quirk::MemCopyFacts;

pub(super) struct CopySession {
    queue: ExecQueue,
    timeline: Timeline,
    vm: CopyVm,
    staging: Staging,
    retired: Option<Staging>,
    pat_index: u16,
    mem_copy: MemCopyFacts,
    point: u64,
}

impl CopySession {
    pub(super) fn open(node: &Arc<dyn Node>) -> Result<Option<CopySession>, CopyError> {
        let Some(engine) = copy_engine(&**node)? else {
            return Ok(None);
        };
        let page = usize::try_from(page_size().get()).map_err(|_| CopyError::OutOfMemory)?;
        let staging = Staging::new(page)?;
        let vm = CopyVm::new(node)?;
        let queue = ExecQueue::new(node, &vm, engine.instance)?;
        let timeline = Timeline::new(node)?;
        // SAFETY: the staging buffer goes after the VM, here and in the copy session.
        let map = unsafe { staging.map(engine.pat_index) };
        bind(&**node, vm.id, &[map], BindReturn::Waited)?;
        Ok(Some(CopySession {
            queue,
            timeline,
            vm,
            staging,
            retired: None,
            pat_index: engine.pat_index,
            mem_copy: engine.mem_copy,
            point: 0,
        }))
    }

    fn node(&self) -> &dyn Node {
        &*self.vm.node
    }

    fn read_parts(&mut self, parts: &mut [Part<&mut [u8]>]) -> Result<(), CopyError> {
        let places = Places::of(parts)?;
        self.bind_objects(&places.maps(self.pat_index)?, BindReturn::Waited)?;
        let mut chunk = Chunk::new(self.mem_copy);
        for number in 0..parts.len() {
            let (offset, end) = (parts[number].offset, parts[number].end());
            let start = offset - offset % MEM_COPY_PAGE;
            for piece in cut_at_multiples(start..end.next_multiple_of(MEM_COPY_PAGE), PIECE) {
                let len = piece.end - piece.start;
                if !chunk.fits(chunk.data + len) {
                    let full = mem::replace(&mut chunk, Chunk::new(self.mem_copy));
                    self.read_chunk(full, parts)?;
                }
                let at = chunk.data;
                let (first, last) = (piece.start.max(offset), piece.end.min(end));
                let copied = Staged {
                    part: number,
                    offset: to_usize(first - offset)?,
                    run: to_usize(at + first - piece.start)?..to_usize(at + last - piece.start)?,
                };
                let source = places.address(number, piece.start);
                chunk.push(source, STAGING_VA + at, at..at + len, copied)?;
            }
        }
        self.read_chunk(chunk, parts)?;
        self.bind_objects(&[places.unmap()], BindReturn::Ordered)
    }

    fn bind_objects(&self, ops: &[ObjectOp], returns: BindReturn) -> Result<(), CopyError> {
        bind_objects(self.node(), self.vm.id, ops, returns).map_err(CopyError::from)
    }

    fn read_chunk(
        &mut self,
        chunk: Chunk<Staged>,
        parts: &mut [Part<&mut [u8]>],
    ) -> Result<(), CopyError> {
        let copies = self.run(chunk, |_, _| {})?;
        let staged = self.staging.bytes();
        for Staged { part, offset, run } in copies {
            let bytes = &mut parts[part].bytes[offset..offset + run.len()];
            bytes.copy_from_slice(&staged[run]);
        }
        Ok(())
    }

    fn write_parts(&mut self, parts: &[Part<&[u8]>]) -> Result<(), CopyError> {
        let places = Places::of(parts)?;
        self.bind_objects(&places.maps(self.pat_index)?, BindReturn::Waited)?;
        let mut chunk = Chunk::new(self.mem_copy);
        for (number, part) in parts.iter().enumerate() {
            for piece in cut_at_multiples(part.offset..part.end(), PIECE) {
                let len = piece.end - piece.start;
                let whole_page = piece.end / MEM_COPY_PAGE > piece.start.div_ceil(MEM_COPY_PAGE);
                let place = |data: u64| {
                    if whole_page {
                        data.next_multiple_of(MEM_COPY_PAGE) + piece.start % MEM_COPY_PAGE
                    } else {
                        data
                    }
                };
                if !chunk.fits(place(chunk.data) + len) {
                    let full = mem::replace(&mut chunk, Chunk::new(self.mem_copy));
                    self.write_chunk(full)?;
                }
                let at = place(chunk.data);
                let from = to_usize(piece.start - part.offset)?;
                let copied = Filled {
                    at: to_usize(at)?,
                    bytes: &part.bytes[from..from + to_usize(len)?],
                };
                let target = places.address(number, piece.start);
                chunk.push(STAGING_VA + at, target, at..at + len, copied)?;
            }
        }
        self.write_chunk(chunk)?;
        self.bind_objects(&[places.unmap()], BindReturn::Ordered)
    }

    fn write_chunk(&mut self, chunk: Chunk<Filled<'_>>) -> Result<(), CopyError> {
        let fill = |staging: &mut [u8], copies: &[Filled<'_>]| {
            for &Filled { at, bytes } in copies {
                staging[at..at + bytes.len()].copy_from_slice(bytes);
            }
        };
        self.run(chunk, fill).map(drop)
    }

    fn run<T>(
        &mut self,
        chunk: Chunk<T>,
        fill: impl FnOnce(&mut [u8], &[T]),
    ) -> Result<Vec<T>, CopyError> {
        if chunk.copies.is_empty() {
            return Ok(chunk.copies);
        }
        let commands = chunk.batch.end()?;
        let commands = commands.as_bytes();
        let batch_at = chunk.data.next_multiple_of(BATCH_ALIGN);
        let (data, batch) = (to_usize(chunk.data)?, to_usize(batch_at)?);
        let bytes = self.staging(batch + commands.len())?.bytes_mut();
        fill(&mut bytes[..data], &chunk.copies);
        bytes[batch..batch + commands.len()].copy_from_slice(commands);
        self.exec(STAGING_VA + batch_at)?;
        Ok(chunk.copies)
    }

    fn staging(&mut self, len: usize) -> Result<&mut Staging, CopyError> {
        if self.staging.len < len {
            let new = Staging::new(len.next_power_of_two())?;
            let unmap = ObjectOp::unmap(&(STAGING_VA..STAGING_VA + self.staging.len as u64));
            // SAFETY: the new buffer goes after the VM, in the copy session or as `retired`.
            let map = unsafe { new.map(self.pat_index) };
            let bound = bind(
                self.node(),
                self.vm.id,
                &[unmap.into(), map],
                BindReturn::Waited,
            );
            if let Err(error) = bound {
                self.retired = Some(new);
                return Err(error.into());
            }
            drop(mem::replace(&mut self.staging, new));
        }
        Ok(&mut self.staging)
    }

    fn exec(&mut self, address: u64) -> Result<(), CopyError> {
        self.point += 1;
        let signal = Sync::signal(Signal::Timeline {
            handle: self.timeline.handle,
            point: self.point,
        });
        let mut exec = DrmXeExec {
            exec_queue_id: self.queue.id,
            num_syncs: 1,
            syncs: (&raw const signal).addr() as u64,
            address,
            num_batch_buffer: 1,
            ..Default::default()
        };
        // SAFETY: `EXEC` is the only way to run a batch, and its struct is the one of the
        // command. It has no extension, and points to one sync entry, which lives until the
        // ioctl returns. The batch lies in the staging buffer, which the VM maps until the copier
        // waited for the batch below.
        unsafe { call(self.node(), DRM_IOCTL_XE_EXEC, &mut exec) }.map_err(CopyError::Exec)?;
        let mut wait = DrmSyncobjTimelineWait {
            handles: (&raw const self.timeline.handle).addr() as u64,
            points: (&raw const self.point).addr() as u64,
            timeout_nsec: SYNCOBJ_WAIT_NO_DEADLINE,
            count_handles: 1,
            ..Default::default()
        };
        loop {
            // SAFETY: the ioctl is the only way to wait for a point of a timeline syncobj, and
            // the struct is the one of the command. It points to one handle and to one point,
            // which live until the ioctl returns, and the kernel only reads them.
            match unsafe { call(self.node(), DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT, &mut wait) } {
                Err(errno) if errno == Errno::EINTR => {}
                waited => break waited,
            }
        }
        .map_err(CopyError::Wait)?;
        let banned = queue::banned(self.queue.id, |cmd, ban| {
            // SAFETY: the ioctl is the only way to the ban property of a queue, and the struct is
            // the one of the command. xe reads no extension (`xe_exec_queue_get_property_ioctl`
            // in `xe_exec_queue.c` of Linux 7.2.9), and the rest are an id, a property and the
            // value that it returns, so the kernel follows no pointer.
            unsafe { call(self.node(), cmd, ban) }
        })
        .map_err(CopyError::ReadBan)?;
        if banned {
            return Err(CopyError::Banned);
        }
        Ok(())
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
        STAGING_LEN
    }
}

fn to_usize(offset: u64) -> Result<usize, CopyError> {
    usize::try_from(offset).map_err(|_| CopyError::OutOfMemory)
}
