// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;

use ftlproxy_host_driver::copy::Part;

use super::{BIND_ALIGN, CopyError, OBJECT_ALIGN, OBJECTS_VA};
use crate::bind::{ObjectMap, ObjectOp};

pub(super) struct Places {
    places: Vec<Place>,
    of_part: Vec<usize>,
}

struct Place {
    handle: u32,
    start: u64,
    end: u64,
    address: u64,
}

impl Places {
    pub(super) fn of<B: AsRef<[u8]>>(parts: &[Part<B>]) -> Result<Places, CopyError> {
        let mut places: Vec<Place> = Vec::new();
        let mut of_part = Vec::new();
        let mut by_handle = HashMap::new();
        of_part
            .try_reserve_exact(parts.len())
            .map_err(|_| CopyError::OutOfMemory)?;
        for part in parts {
            let start = part.offset - part.offset % BIND_ALIGN;
            let end = part
                .end()
                .next_multiple_of(BIND_ALIGN)
                .min(part.object.size);
            let handle = part.object.handle;
            let index = if let Some(&index) = by_handle.get(&handle) {
                let place: &mut Place = &mut places[index];
                (place.start, place.end) = (place.start.min(start), place.end.max(end));
                index
            } else {
                places.try_reserve(1).map_err(|_| CopyError::OutOfMemory)?;
                by_handle
                    .try_reserve(1)
                    .map_err(|_| CopyError::OutOfMemory)?;
                let _new = by_handle.insert(handle, places.len());
                places.push(Place {
                    handle,
                    start,
                    end,
                    address: 0,
                });
                places.len() - 1
            };
            of_part.push(index);
        }
        let mut address = OBJECTS_VA;
        for place in &mut places {
            place.address = address;
            address += (place.end - place.start).next_multiple_of(OBJECT_ALIGN);
        }
        Ok(Places { places, of_part })
    }

    pub(super) fn address(&self, part: usize, offset: u64) -> u64 {
        let place = &self.places[self.of_part[part]];
        place.address + offset - place.start
    }

    pub(super) fn maps(&self, pat_index: u16) -> Result<Vec<ObjectOp>, CopyError> {
        let mut maps = Vec::new();
        maps.try_reserve_exact(self.places.len())
            .map_err(|_| CopyError::OutOfMemory)?;
        for place in &self.places {
            maps.push(ObjectOp::map(&ObjectMap {
                handle: place.handle,
                offset: place.start,
                addr: place.address,
                range: place.end - place.start,
                pat_index,
            }));
        }
        Ok(maps)
    }

    pub(super) fn unmap(&self) -> ObjectOp {
        let end = self.places.last().map_or(OBJECTS_VA, |place| {
            place.address + (place.end - place.start).next_multiple_of(OBJECT_ALIGN)
        });
        ObjectOp::unmap(&(OBJECTS_VA..end))
    }
}
