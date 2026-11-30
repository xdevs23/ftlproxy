// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;

use ftlproxy_uapi::drm::DrmGemClose;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_GEM_CREATE, DRM_IOCTL_XE_GEM_MMAP_OFFSET, DRM_XE_GEM_CPU_CACHING_WB,
    DRM_XE_GEM_CPU_CACHING_WC, DRM_XE_GEM_CREATE_FLAG_NEEDS_VISIBLE_VRAM, DrmXeGemCreate,
    DrmXeGemMmapOffset,
};
use ftlproxy_wire::pages::PAGE_SIZE as PAGE;
use ftlproxy_xe::gem::SYSTEM_MEMORY;

use crate::error::MemtestError;
use crate::handle::Handle;
use crate::mapping::Mapping;
use crate::report::{Failed, Got, Step, StepKind, failed};
use crate::{Cli, ioctl};

pub(crate) struct Object<'file> {
    pub(crate) mapping: Mapping,
    pub(crate) gem: Handle<'file, DrmGemClose>,
    pub(crate) size: u64,
}

impl<'file> Object<'file> {
    pub(crate) fn create(
        cli: &Cli,
        vram: Option<u32>,
        file: &'file File,
        index: usize,
        steps: &mut Vec<Step>,
    ) -> Result<Object<'file>, Failed> {
        let (gem, size) = create_gem(file, vram, 0, steps)?;
        let offset = mmap_offset(file, &gem, steps)?;
        if cli.map_private {
            refuse_private(file, offset, length(size))?;
            steps.push(Step::new(StepKind::MapPrivate, Got::Nothing));
        }
        let mapping = map_shared(file, offset, length(size), steps)?;
        write_pattern(&mapping, index, steps)?;
        Ok(Object { mapping, gem, size })
    }

    pub(crate) fn map(
        file: &'file File,
        gem: Handle<'file, DrmGemClose>,
        size: u64,
        steps: &mut Vec<Step>,
    ) -> Result<Object<'file>, Failed> {
        let offset = mmap_offset(file, &gem, steps)?;
        let mapping = map_shared(file, offset, length(size), steps)?;
        Ok(Object { mapping, gem, size })
    }

    pub(crate) fn close(self, steps: &mut Vec<Step>) -> Result<(), Failed> {
        self.mapping.unmap().map_err(failed(StepKind::Unmap))?;
        steps.push(Step::new(StepKind::Unmap, Got::Nothing));
        self.gem.destroy(steps)
    }
}

pub(crate) fn create_gem<'file>(
    file: &'file File,
    vram: Option<u32>,
    vm: u32,
    steps: &mut Vec<Step>,
) -> Result<(Handle<'file, DrmGemClose>, u64), Failed> {
    let mut create = match vram {
        Some(placement) => DrmXeGemCreate {
            size: 16 * PAGE as u64,
            placement,
            flags: DRM_XE_GEM_CREATE_FLAG_NEEDS_VISIBLE_VRAM,
            cpu_caching: caching(DRM_XE_GEM_CPU_CACHING_WC),
            vm_id: vm,
            ..Default::default()
        },
        None => DrmXeGemCreate {
            size: 2 * PAGE as u64,
            placement: SYSTEM_MEMORY,
            cpu_caching: caching(DRM_XE_GEM_CPU_CACHING_WB),
            vm_id: vm,
            ..Default::default()
        },
    };
    ioctl(file, DRM_IOCTL_XE_GEM_CREATE, &mut create).map_err(failed(StepKind::GemCreate))?;
    let (handle, size) = (create.handle, create.size);
    steps.push(Step::new(StepKind::GemCreate, Got::Object { handle, size }));
    Ok((Handle::new(file, handle), size))
}

fn mmap_offset(
    file: &File,
    gem: &Handle<'_, DrmGemClose>,
    steps: &mut Vec<Step>,
) -> Result<u64, Failed> {
    let mut mmap_offset = DrmXeGemMmapOffset {
        handle: gem.id(),
        ..Default::default()
    };
    ioctl(file, DRM_IOCTL_XE_GEM_MMAP_OFFSET, &mut mmap_offset)
        .map_err(failed(StepKind::MmapOffset))?;
    let offset = mmap_offset.offset;
    steps.push(Step::new(StepKind::MmapOffset, Got::MmapOffset { offset }));
    Ok(offset)
}

fn map_shared(
    file: &File,
    offset: u64,
    len: usize,
    steps: &mut Vec<Step>,
) -> Result<Mapping, Failed> {
    let mapping =
        Mapping::new(file, offset, len, libc::MAP_SHARED).map_err(failed(StepKind::Map))?;
    steps.push(Step::new(StepKind::Map, Got::Nothing));
    Ok(mapping)
}

pub(crate) fn length(size: u64) -> usize {
    usize::try_from(size).expect("the object fits in the address space")
}

pub(crate) fn write_pattern(
    mapping: &Mapping,
    index: usize,
    steps: &mut Vec<Step>,
) -> Result<(), Failed> {
    let pattern = pattern(index);
    mapping.write(PAGE, &pattern);
    if mapping.read(PAGE, PAGE) != pattern || mapping.read(0, PAGE) != [0; PAGE] {
        return Err(failed(StepKind::WritePattern)(MemtestError::PatternMissing));
    }
    let written = Got::Bytes {
        offset: PAGE,
        len: PAGE,
    };
    steps.push(Step::new(StepKind::WritePattern, written));
    Ok(())
}

fn refuse_private(file: &File, offset: u64, len: usize) -> Result<(), Failed> {
    match Mapping::new(file, offset, len, libc::MAP_PRIVATE) {
        Err(MemtestError::Mmap(error)) if error.raw_os_error() == Some(libc::EINVAL) => Ok(()),
        Err(error) => Err(failed(StepKind::MapPrivate)(error)),
        Ok(mapping) => {
            mapping.unmap().map_err(failed(StepKind::Unmap))?;
            Err(failed(StepKind::MapPrivate)(
                MemtestError::PrivateMappingAccepted,
            ))
        }
    }
}

const NONZERO_BYTES_PERIOD: u8 = 251;

pub(crate) fn pattern(index: usize) -> Vec<u8> {
    (1..=NONZERO_BYTES_PERIOD)
        .cycle()
        .skip(index)
        .take(PAGE)
        .collect()
}

fn caching(mode: u32) -> u16 {
    mode.try_into().expect("a caching mode is a u16")
}
