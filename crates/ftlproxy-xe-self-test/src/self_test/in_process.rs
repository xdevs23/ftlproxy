// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::fs::File;
use std::num::NonZeroU32;
use std::sync::Arc;

use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_executor::{GpuAccess, MemoryBind, MemoryRun};
use ftlproxy_host_driver::page_size;
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::{narrow, narrow_usize};
use ftlproxy_uapi_xe::{DRM_IOCTL_XE_GEM_CREATE, DRM_XE_GEM_CPU_CACHING_WC, DrmXeGemCreate};
use ftlproxy_wire::session::{Fence, ObjectId, QueueId, SessionVm, VmId};
use rustix::fs::{MemfdFlags, memfd_create};
use vm_memory::{FileOffset, MmapRegion, VolatileMemory};

use super::failure::{ReadBackPlace, SelfTestFailed, StepFailure};
use super::found::hex_list;
use super::ioctl::NO_EXTENSIONS;
use super::region::{Region, placement};
use super::setup::{Bind, Vm};
use super::{ADDRESS, DONE, FENCE, FENCE_AT, SIZE, STORED, STORED_AT, SelfTest, VALUE};

const MEMORY_PAGES: u64 = 3;
const MEMORY_PAGE_COUNT: usize = const { narrow_usize(MEMORY_PAGES) };
const MEMORY_ADDRESS: u64 = 0x30_0000;
const MEMORY_BATCH: u64 = 1024;
const VRAM_ADDRESS: u64 = 0x20_0000;
const VRAM_BATCH: u64 = 2048;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Step {
    MemoryBind,
    MemoryExec,
    MemoryStored,
    MemoryUnbind,
    VramObject,
    VramExec,
    VramMapped,
    VramTeardown,
}

impl Step {
    pub(super) fn name(self) -> &'static str {
        match self {
            Step::MemoryBind => "memory bind",
            Step::MemoryExec => "memory exec",
            Step::MemoryStored => "memory stored",
            Step::MemoryUnbind => "memory unbind",
            Step::VramObject => "vram object",
            Step::VramExec => "vram exec",
            Step::VramMapped => "vram mapped",
            Step::VramTeardown => "vram teardown",
        }
    }
}

pub(super) enum Found {
    BoundMemory {
        len: usize,
    },
    StoredThrough {
        fence: Fence,
        targets: Vec<u64>,
    },
    StoredInMemory {
        first: u32,
        fence: u64,
        last_offset: usize,
        last: u32,
    },
    UnboundMemory,
    VramObject(Option<ObjectId>),
    Mapped {
        offset: u64,
        len: u64,
        stored: u32,
    },
    VramGone(ObjectId),
}

impl From<Found> for super::Found {
    fn from(found: Found) -> super::Found {
        super::Found::InProcess(found)
    }
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Found::BoundMemory { len } => write!(
                f,
                "{MEMORY_PAGES} pages of a memfd of {len} bytes at {MEMORY_ADDRESS:#x} in 2 runs, \
                 the last page first, coherent with the CPU"
            ),
            Found::StoredThrough { fence, targets } => write!(
                f,
                "point {} of queue {} signalled after stores to {}",
                fence.point,
                fence.queue,
                hex_list(targets)
            ),
            Found::StoredInMemory {
                first,
                fence,
                last_offset,
                last,
            } => write!(
                f,
                "the memfd contains {first:#x} at offset {STORED}, {fence:#x} at offset {FENCE} \
                 and {last:#x} at offset {last_offset}"
            ),
            Found::UnboundMemory => write!(f, "the pages of the memfd are unmapped"),
            Found::VramObject(Some(object)) => write!(
                f,
                "object {object} of {SIZE} bytes in VRAM at {VRAM_ADDRESS:#x}"
            ),
            Found::VramObject(None) => write!(f, "the device has no {}", Region::Vram),
            Found::Mapped {
                offset,
                len,
                stored,
            } => write!(
                f,
                "{len} bytes of the render node from offset {offset:#x} contain {stored:#x} at \
                 offset {STORED}"
            ),
            Found::VramGone(object) => write!(f, "object {object} is unmapped and closed"),
        }
    }
}

fn step<T>(
    step: Step,
    run: impl FnOnce() -> Result<(T, super::Found), StepFailure>,
) -> Result<T, SelfTestFailed> {
    super::step(super::Step::InProcess(step), run)
}

impl SelfTest<'_> {
    pub(super) fn run_in_process(
        &mut self,
        vm: Vm,
        queue: QueueId,
        object: ObjectId,
        pat_index: u16,
    ) -> Result<(), SelfTestFailed> {
        let memory = step(Step::MemoryBind, || self.bind_memory(vm))?;
        step(Step::MemoryExec, || self.store_memory(queue, object))?;
        step(Step::MemoryStored, || memory_stored(&memory))?;
        step(Step::MemoryUnbind, || self.unbind_memory(vm))?;
        let Some(vram) = step(Step::VramObject, || self.vram_object(vm, pat_index))? else {
            return Ok(());
        };
        let targets = [VRAM_ADDRESS + STORED];
        step(Step::VramExec, || {
            self.store(queue, object, VRAM_BATCH, &targets, None)
        })?;
        step(Step::VramMapped, || self.vram_mapped(vram))?;
        step(Step::VramTeardown, || self.vram_teardown(vm, vram))
    }

    fn bind_memory(&mut self, vm: Vm) -> Result<(Arc<MmapRegion>, super::Found), StepFailure> {
        let bytes = MEMORY_PAGES * page_size().get();
        let len = usize::try_from(bytes).map_err(StepFailure::MemfdLengthOutOfRange)?;
        let file = File::from(
            memfd_create("ftlproxy-xe-self-test", MemfdFlags::CLOEXEC)
                .map_err(StepFailure::MemfdUncreated)?,
        );
        file.set_len(bytes).map_err(StepFailure::MemfdUnsized)?;
        let memory = Arc::new(
            MmapRegion::from_file(FileOffset::new(file, 0), len)
                .map_err(StepFailure::MemfdMapFailed)?,
        );
        let page = len / MEMORY_PAGE_COUNT;
        let last = len - page;
        let run = |offset, len, addr| MemoryRun {
            memory: memory.clone(),
            offset,
            len,
            addr,
        };
        let runs = vec![
            run(last, page, MEMORY_ADDRESS),
            run(0, last, MEMORY_ADDRESS + page_size().get()),
        ];
        let bind = MemoryBind {
            vm: vm_id(vm)?,
            runs,
            access: GpuAccess::ReadWrite,
        };
        (self.session.bind_memory(bind)).map_err(StepFailure::MemoryBindRefused)?;
        Ok((memory, Found::BoundMemory { len }.into()))
    }

    fn store_memory(
        &mut self,
        queue: QueueId,
        object: ObjectId,
    ) -> Result<((), super::Found), StepFailure> {
        let first_memfd_page = MEMORY_ADDRESS + page_size().get();
        let targets = [MEMORY_ADDRESS + STORED, first_memfd_page + STORED];
        self.store(
            queue,
            object,
            MEMORY_BATCH,
            &targets,
            Some(first_memfd_page + FENCE),
        )
    }

    fn store(
        &mut self,
        queue: QueueId,
        object: ObjectId,
        at: u64,
        targets: &[u64],
        user_fence: Option<u64>,
    ) -> Result<((), super::Found), StepFailure> {
        let ((), _) = self.batch(object, at, targets)?;
        let (fence, _) = self.exec(queue, ADDRESS + at, user_fence)?;
        // Source: __emit_job_gen12_render_compute and __emit_job_gen12_simple in
        // drivers/gpu/drm/xe/xe_ring_ops.c of Linux 7.2.9, checked 2026-10-24: a job writes its
        // user fence before the seqno that signals its fence, so the wait for the point suffices.
        self.wait(fence, None)?;
        let targets = targets.to_vec();
        Ok(((), Found::StoredThrough { fence, targets }.into()))
    }

    fn unbind_memory(&mut self, vm: Vm) -> Result<((), super::Found), StepFailure> {
        (self
            .session
            .unbind(vm_id(vm)?, MEMORY_ADDRESS, MEMORY_PAGES * page_size().get()))
        .map_err(StepFailure::MemoryUnbindRefused)?;
        Ok(((), Found::UnboundMemory.into()))
    }

    fn vram_object(
        &mut self,
        vm: Vm,
        pat_index: u16,
    ) -> Result<(Option<ObjectId>, super::Found), StepFailure> {
        let Some(region) = self.region(Region::Vram)? else {
            return Ok((None, Found::VramObject(None).into()));
        };
        let create = DrmXeGemCreate {
            size: SIZE,
            flags: Region::Vram.flags(),
            placement: placement(&region)?,
            cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WC) },
            ..Default::default()
        };
        let created = self.call(DRM_IOCTL_XE_GEM_CREATE, &create, &[NO_EXTENSIONS])?;
        let object = ObjectId::new(created.args.handle).ok_or(StepFailure::ObjectIdZero)?;
        let map = Bind::Map {
            object,
            addr: VRAM_ADDRESS,
            pat_index,
        };
        let ((), _) = self.bind(vm, map)?;
        Ok((Some(object), Found::VramObject(Some(object)).into()))
    }

    fn vram_mapped(&mut self, object: ObjectId) -> Result<((), super::Found), StepFailure> {
        let source = (self.session.object_file(object)).map_err(StepFailure::ObjectFileUnread)?;
        let (offset, len) = (source.offset, source.len);
        let file = FileOffset::from_arc(source.file, offset);
        let size = usize::try_from(len).map_err(StepFailure::MappingLengthOutOfRange)?;
        let mapping =
            MmapRegion::<()>::from_file(file, size).map_err(StepFailure::ObjectMapFailed)?;
        let stored = mapping
            .get_ref::<u32>(STORED_AT)
            .map_err(StepFailure::MappingUnread)?
            .load();
        if stored != VALUE {
            return Err(StepFailure::ValueMismatch {
                place: ReadBackPlace::Mapping,
                offset: STORED_AT,
                found: stored.into(),
                expected: VALUE.into(),
            });
        }
        let found = Found::Mapped {
            offset,
            len,
            stored,
        };
        Ok(((), found.into()))
    }

    fn vram_teardown(
        &mut self,
        vm: Vm,
        object: ObjectId,
    ) -> Result<((), super::Found), StepFailure> {
        let ((), _) = self.bind(vm, Bind::Unmap { addr: VRAM_ADDRESS })?;
        let close = GemCloseArgs {
            handle: object.get(),
            pad: 0,
        };
        let _closed = self.call(DRM_IOCTL_GEM_CLOSE, &close, &[])?;
        Ok(((), Found::VramGone(object).into()))
    }
}

fn vm_id(vm: Vm) -> Result<SessionVm, StepFailure> {
    let created = NonZeroU32::new(vm.0)
        .map(VmId)
        .ok_or(StepFailure::VmIdZero)?;
    Ok(SessionVm::Created(created))
}

fn memory_stored(memory: &MmapRegion) -> Result<((), super::Found), StepFailure> {
    let page = memory.size() / MEMORY_PAGE_COUNT;
    let stored = |offset: usize| -> Result<u32, StepFailure> {
        let value = memory
            .get_ref::<u32>(offset)
            .map_err(StepFailure::MemfdUnread)?
            .load();
        if value != VALUE {
            return Err(StepFailure::ValueMismatch {
                place: ReadBackPlace::Memfd,
                offset,
                found: value.into(),
                expected: VALUE.into(),
            });
        }
        Ok(value)
    };
    let first = stored(STORED_AT)?;
    let last_offset = (MEMORY_PAGE_COUNT - 1) * page + STORED_AT;
    let last = stored(last_offset)?;
    let fence = memory
        .get_ref::<u64>(FENCE_AT)
        .map_err(StepFailure::MemfdUnread)?
        .load();
    if fence != DONE {
        return Err(StepFailure::ValueMismatch {
            place: ReadBackPlace::Memfd,
            offset: FENCE_AT,
            found: fence,
            expected: DONE,
        });
    }
    let found = Found::StoredInMemory {
        first,
        fence,
        last_offset,
        last,
    };
    Ok(((), found.into()))
}
