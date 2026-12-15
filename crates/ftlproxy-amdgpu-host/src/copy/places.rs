// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::sync::Arc;

use ftlproxy_host_driver::Node;
use ftlproxy_host_driver::copy::Part;
use ftlproxy_uapi_amdgpu::DrmAmdgpuBoListEntry;

use super::CopyError;
use super::device::{VaLayout, clear_va, close_handle, map_va};

struct Place {
    handle: u32,
    start: u64,
    end: u64,
    va: u64,
}

pub(super) struct MappedTargets {
    copy_node: Arc<dyn Node>,
    imported_handles: Vec<u32>,
    mapped_spans: Vec<(u64, u64)>,
    places: Vec<Place>,
    of_part: Vec<Option<usize>>,
}

impl MappedTargets {
    pub(super) fn prepare<B: AsRef<[u8]>>(
        session_node: &dyn Node,
        copy_node: &Arc<dyn Node>,
        layout: VaLayout,
        parts: &[Part<B>],
        writable: bool,
    ) -> Result<MappedTargets, CopyError> {
        let mut targets = MappedTargets {
            copy_node: copy_node.clone(),
            imported_handles: Vec::new(),
            mapped_spans: Vec::new(),
            places: Vec::new(),
            of_part: Vec::new(),
        };
        targets
            .of_part
            .try_reserve_exact(parts.len())
            .map_err(|_| CopyError::OutOfMemory)?;

        let mut session_to_imported: HashMap<u32, u32> = HashMap::new();
        let mut imported_to_place: HashMap<u32, usize> = HashMap::new();

        for part in parts {
            let len =
                u64::try_from(part.bytes.as_ref().len()).map_err(|_| CopyError::InvalidRange)?;
            if len == 0 {
                targets.of_part.push(None);
                continue;
            }
            let part_end = part
                .offset
                .checked_add(len)
                .ok_or(CopyError::InvalidRange)?;
            let start = part.offset - part.offset % layout.va_align;
            let end = part_end
                .checked_next_multiple_of(layout.va_align)
                .map_or(part.object.size, |aligned| aligned.min(part.object.size));

            let imported = if let Some(&imported) = session_to_imported.get(&part.object.handle) {
                imported
            } else {
                targets
                    .imported_handles
                    .try_reserve(1)
                    .map_err(|_| CopyError::OutOfMemory)?;
                session_to_imported
                    .try_reserve(1)
                    .map_err(|_| CopyError::OutOfMemory)?;
                let fd = session_node
                    .handle_to_fd(part.object.handle)
                    .map_err(CopyError::Export)?;
                let imported = copy_node
                    .fd_to_handle(fd.as_fd())
                    .map_err(CopyError::Import)?;
                drop(fd);
                let previous = session_to_imported.insert(part.object.handle, imported);
                debug_assert!(previous.is_none());
                if !imported_to_place.contains_key(&imported) {
                    targets.imported_handles.push(imported);
                }
                imported
            };

            let index = if let Some(&index) = imported_to_place.get(&imported) {
                let place = &mut targets.places[index];
                place.start = place.start.min(start);
                place.end = place.end.max(end);
                index
            } else {
                targets
                    .places
                    .try_reserve(1)
                    .map_err(|_| CopyError::OutOfMemory)?;
                imported_to_place
                    .try_reserve(1)
                    .map_err(|_| CopyError::OutOfMemory)?;
                let index = targets.places.len();
                let previous = imported_to_place.insert(imported, index);
                debug_assert!(previous.is_none());
                targets.places.push(Place {
                    handle: imported,
                    start,
                    end,
                    va: 0,
                });
                index
            };
            targets.of_part.push(Some(index));
        }

        targets.assign_vas(layout)?;
        targets.map_places(writable)?;
        Ok(targets)
    }

    fn assign_vas(&mut self, layout: VaLayout) -> Result<(), CopyError> {
        let mut next_va = layout.objects_va;
        for place in &mut self.places {
            let map_size = place
                .end
                .checked_sub(place.start)
                .ok_or(CopyError::InvalidRange)?;
            let va_span = map_size
                .checked_next_multiple_of(layout.va_align)
                .ok_or(CopyError::OutOfVaSpace)?;
            let va_end = next_va
                .checked_add(va_span)
                .ok_or(CopyError::OutOfVaSpace)?;
            if va_end > layout.va_max {
                return Err(CopyError::OutOfVaSpace);
            }
            place.va = next_va;
            next_va = va_end;
        }
        Ok(())
    }

    fn map_places(&mut self, writable: bool) -> Result<(), CopyError> {
        self.mapped_spans
            .try_reserve_exact(self.places.len())
            .map_err(|_| CopyError::OutOfMemory)?;
        for place in &self.places {
            let map_size = place.end - place.start;
            map_va(
                &*self.copy_node,
                place.handle,
                place.va,
                place.start,
                map_size,
                writable,
            )
            .map_err(CopyError::MapVa)?;
            self.mapped_spans.push((place.va, map_size));
        }
        Ok(())
    }

    pub(super) fn address(&self, part: usize, offset: u64) -> Result<u64, CopyError> {
        let index = self
            .of_part
            .get(part)
            .copied()
            .flatten()
            .ok_or(CopyError::InvalidRange)?;
        let place = &self.places[index];
        let delta = offset
            .checked_sub(place.start)
            .ok_or(CopyError::InvalidRange)?;
        place.va.checked_add(delta).ok_or(CopyError::OutOfVaSpace)
    }

    pub(super) fn bo_list_entries(
        &self,
        staging_handle: u32,
    ) -> Result<Vec<DrmAmdgpuBoListEntry>, CopyError> {
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(1 + self.places.len())
            .map_err(|_| CopyError::OutOfMemory)?;
        entries.push(DrmAmdgpuBoListEntry {
            bo_handle: staging_handle,
            bo_priority: 0,
        });
        for place in &self.places {
            entries.push(DrmAmdgpuBoListEntry {
                bo_handle: place.handle,
                bo_priority: 0,
            });
        }
        Ok(entries)
    }

    pub(super) fn finish(mut self) -> Result<(), CopyError> {
        let mut first_error = None;
        for (va, size) in self.mapped_spans.drain(..).rev() {
            if let Err(errno) = clear_va(&*self.copy_node, va, size)
                && first_error.is_none()
            {
                first_error = Some(CopyError::UnmapVa(errno));
            }
        }
        for handle in self.imported_handles.drain(..).rev() {
            if let Err(errno) = close_handle(&*self.copy_node, handle)
                && first_error.is_none()
            {
                first_error = Some(CopyError::Close(errno));
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for MappedTargets {
    fn drop(&mut self) {
        for (va, size) in self.mapped_spans.drain(..).rev() {
            let _gone = clear_va(&*self.copy_node, va, size);
        }
        for handle in self.imported_handles.drain(..).rev() {
            let _gone = close_handle(&*self.copy_node, handle);
        }
    }
}
