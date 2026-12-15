// SPDX-License-Identifier: GPL-3.0-only

use std::ops::Range as Span;
use std::sync::Arc;

use ftlproxy_host_driver::bind::{BindError, MemoryBindError, MemoryBinder, MemoryMap};
use ftlproxy_host_driver::{Node, call};
use ftlproxy_uapi::drm::{DRM_IOCTL_GEM_CLOSE, DrmGemClose};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_GEM_USERPTR_READONLY, AMDGPU_GEM_USERPTR_REGISTER, AMDGPU_GEM_USERPTR_VALIDATE,
    AMDGPU_VA_OP_CLEAR, AMDGPU_VA_OP_MAP, AMDGPU_VM_PAGE_EXECUTABLE, AMDGPU_VM_PAGE_READABLE,
    AMDGPU_VM_PAGE_WRITEABLE, DRM_IOCTL_AMDGPU_GEM_USERPTR, DRM_IOCTL_AMDGPU_GEM_VA,
    DrmAmdgpuGemUserptr, DrmAmdgpuGemVa,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::SessionVm;

struct MappedUserptr {
    remaining: Vec<Span<u64>>,
    handle: u32,
}

pub(crate) struct UserptrBinder {
    node: Arc<dyn Node>,
    mapped: Vec<MappedUserptr>,
}

impl UserptrBinder {
    pub(crate) fn new(node: &Arc<dyn Node>) -> UserptrBinder {
        UserptrBinder {
            node: node.clone(),
            mapped: Vec::new(),
        }
    }

    fn release_mapped_span(&mut self, span: &Span<u64>) -> Result<(), Errno> {
        let mut first_error = None;
        self.mapped.retain_mut(|entry| {
            subtract_span(&mut entry.remaining, span);
            if !entry.remaining.is_empty() {
                return true;
            }
            match close_handle(&*self.node, entry.handle) {
                Ok(()) => false,
                Err(errno) => {
                    if first_error.is_none() {
                        first_error = Some(errno);
                    }
                    true
                }
            }
        });
        first_error.map_or(Ok(()), Err)
    }

    fn rollback(&mut self, added: Vec<MappedUserptr>) {
        for entry in added.into_iter().rev() {
            let mut still_mapped = Vec::new();
            for span in entry.remaining {
                if clear_va(&*self.node, &span).is_err() {
                    still_mapped.push(span);
                }
            }
            if !still_mapped.is_empty() || close_handle(&*self.node, entry.handle).is_err() {
                self.mapped.push(MappedUserptr {
                    remaining: still_mapped,
                    handle: entry.handle,
                });
            }
        }
    }
}

fn require_file_vm(vm: SessionVm) -> Result<(), BindError> {
    match vm {
        SessionVm::OfFile => Ok(()),
        SessionVm::Created(_) => Err(BindError::Refused(Errno::EINVAL)),
    }
}

/// # Safety
///
/// The memory range described by `map` must remain mapped, readable and, unless `map.read_only()`,
/// writable for as long as the returned userptr BO remains open and mapped in the GPU VM.
unsafe fn create_userptr(node: &dyn Node, map: &MemoryMap) -> Result<u32, Errno> {
    let mut userptr = DrmAmdgpuGemUserptr {
        addr: map.start() as u64,
        size: map.range(),
        flags: AMDGPU_GEM_USERPTR_REGISTER
            | AMDGPU_GEM_USERPTR_VALIDATE
            | if map.read_only() {
                AMDGPU_GEM_USERPTR_READONLY
            } else {
                0
            },
        handle: 0,
    };
    // SAFETY: `DRM_IOCTL_AMDGPU_GEM_USERPTR` is the only way on amdgpu to wrap host memory into a
    // GEM object. The struct matches the command and the caller vouches for the lifetime and
    // access mode of `map`.
    unsafe { call(node, DRM_IOCTL_AMDGPU_GEM_USERPTR, &mut userptr) }?;
    Ok(userptr.handle)
}

fn map_va(node: &dyn Node, handle: u32, map: &MemoryMap) -> Result<(), Errno> {
    let mut va = DrmAmdgpuGemVa {
        handle,
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE
            | if map.read_only() {
                0
            } else {
                AMDGPU_VM_PAGE_WRITEABLE
            }
            | if map.executable() {
                AMDGPU_VM_PAGE_EXECUTABLE
            } else {
                0
            },
        va_address: map.addr(),
        offset_in_bo: 0,
        map_size: map.range(),
        ..Default::default()
    };
    // SAFETY: `DRM_IOCTL_AMDGPU_GEM_VA` carries only integer fields when `num_syncobj_handles == 0`
    // and `input_fence_syncobj_handles == 0`, so the kernel follows no pointer.
    unsafe { call(node, DRM_IOCTL_AMDGPU_GEM_VA, &mut va) }
}

fn clear_va(node: &dyn Node, span: &Span<u64>) -> Result<(), Errno> {
    let map_size = span.end.checked_sub(span.start).ok_or(Errno::EINVAL)?;
    let mut va = DrmAmdgpuGemVa {
        handle: 0,
        operation: AMDGPU_VA_OP_CLEAR,
        flags: 0,
        va_address: span.start,
        offset_in_bo: 0,
        map_size,
        ..Default::default()
    };
    // SAFETY: `DRM_IOCTL_AMDGPU_GEM_VA` carries only integer fields when `num_syncobj_handles == 0`
    // and `input_fence_syncobj_handles == 0`, so the kernel follows no pointer.
    unsafe { call(node, DRM_IOCTL_AMDGPU_GEM_VA, &mut va) }
}

fn close_handle(node: &dyn Node, handle: u32) -> Result<(), Errno> {
    let mut close = DrmGemClose { handle, pad: 0 };
    // SAFETY: `DRM_IOCTL_GEM_CLOSE` takes only a handle and zero padding, so the kernel follows no
    // pointer.
    unsafe { call(node, DRM_IOCTL_GEM_CLOSE, &mut close) }
}

fn subtract_span(spans: &mut Vec<Span<u64>>, removed: &Span<u64>) {
    let mut updated = Vec::with_capacity(spans.len());
    for span in spans.drain(..) {
        if removed.end <= span.start || removed.start >= span.end {
            updated.push(span);
            continue;
        }
        if span.start < removed.start {
            updated.push(span.start..removed.start);
        }
        if removed.end < span.end {
            updated.push(removed.end..span.end);
        }
    }
    *spans = updated;
}

impl MemoryBinder for UserptrBinder {
    fn bind(&mut self, vm: SessionVm, maps: &[MemoryMap]) -> Result<(), MemoryBindError> {
        require_file_vm(vm).map_err(MemoryBindError::Bind)?;
        let mut added = Vec::with_capacity(maps.len());
        for map in maps {
            let Some(end) = map.addr().checked_add(map.range()) else {
                self.rollback(added);
                return Err(MemoryBindError::Bind(BindError::Refused(Errno::EINVAL)));
            };
            // SAFETY: `MemoryMap`'s constructor contract guarantees the backing memory stays
            // mapped with the requested access for as long as the GPU VM maps it.
            let handle = match unsafe { create_userptr(&*self.node, map) } {
                Ok(handle) => handle,
                Err(errno) => {
                    self.rollback(added);
                    return Err(if errno == Errno::EFAULT {
                        MemoryBindError::Unreachable
                    } else {
                        MemoryBindError::Bind(BindError::Refused(errno))
                    });
                }
            };
            if let Err(errno) = map_va(&*self.node, handle, map) {
                if close_handle(&*self.node, handle).is_err() {
                    self.mapped.push(MappedUserptr {
                        remaining: Vec::new(),
                        handle,
                    });
                }
                self.rollback(added);
                return Err(MemoryBindError::Bind(BindError::Refused(errno)));
            }
            added.push(MappedUserptr {
                remaining: core::iter::once(map.addr()..end).collect(),
                handle,
            });
        }
        self.mapped.extend(added);
        Ok(())
    }

    fn unbind(&mut self, vm: SessionVm, spans: &[Span<u64>]) -> Result<(), BindError> {
        require_file_vm(vm)?;
        for span in spans {
            clear_va(&*self.node, span).map_err(BindError::Refused)?;
            self.release_mapped_span(span)
                .map_err(BindError::Unfinished)?;
        }
        Ok(())
    }

    fn on_unmapped(&mut self, vm: SessionVm, spans: &[Span<u64>]) -> Result<(), BindError> {
        require_file_vm(vm)?;
        for span in spans {
            self.release_mapped_span(span)
                .map_err(BindError::Unfinished)?;
        }
        Ok(())
    }
}
