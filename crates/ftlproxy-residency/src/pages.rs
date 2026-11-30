// SPDX-License-Identifier: GPL-3.0-only

use std::ops::Range;
use std::sync::Arc;

use ftlproxy_executor::MemoryWatch;
use ftlproxy_wire::Errno;
use ftlproxy_wire::pages::{PAGE_SIZE, PageRun};
use vm_memory::{
    GuestAddress, GuestMemory, GuestMemoryBackend, GuestMemoryMmap, GuestMemoryRegion, MmapRegion,
    Permissions,
};

#[derive(Clone)]
pub struct Runs {
    runs: Vec<PageRun>,
    offsets: Vec<u64>,
}

impl Runs {
    #[must_use]
    pub fn new(runs: Vec<PageRun>) -> Runs {
        let offsets = runs
            .iter()
            .scan(0, |offset, run| {
                let start = *offset;
                *offset += run.len;
                Some(start)
            })
            .collect();
        Runs { runs, offsets }
    }

    /// # Errors
    ///
    /// Fails with `EIO` for bytes beyond the object.
    pub fn places(&self, offset: usize, len: usize) -> Result<Vec<(u64, Range<usize>)>, Errno> {
        let offset = u64::try_from(offset).map_err(|_| Errno::EIO)?;
        let first = self
            .offsets
            .partition_point(|start| *start <= offset)
            .saturating_sub(1);
        let runs = self.runs.get(first..).unwrap_or_default();
        let offsets = self.offsets.get(first..).unwrap_or_default();
        let mut places = Vec::new();
        let mut done = 0;
        for (run, start) in runs.iter().zip(offsets) {
            if done == len {
                break;
            }
            let at = offset + u64::try_from(done).map_err(|_| Errno::EIO)?;
            let Some(left) = (start + run.len).checked_sub(at).filter(|left| *left > 0) else {
                break;
            };
            let piece = usize::try_from(left).map_or(len - done, |left| left.min(len - done));
            places.push((run.addr + (at - start), done..done + piece));
            done += piece;
        }
        if done == len {
            Ok(places)
        } else {
            Err(Errno::EIO)
        }
    }

    /// # Errors
    ///
    /// Fails with the error number of an offset that is not in the guest RAM of the object.
    pub fn watch(&self, memory: &GuestMemoryMmap, offset: u64) -> Result<MemoryWatch, Errno> {
        let offset = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
        let places = self.places(offset, size_of::<u64>())?;
        let [(addr, part)] = places.as_slice() else {
            return Err(Errno::EINVAL);
        };
        if part.len() != size_of::<u64>() {
            return Err(Errno::EINVAL);
        }
        let (memory, offset) = guest_mapping(memory, *addr, size_of::<u64>())?;
        Ok(MemoryWatch { memory, offset })
    }
}

/// # Errors
///
/// Fails with `EINVAL` for runs that are not whole pages of the guest RAM.
pub fn check(memory: &GuestMemoryMmap, runs: &[PageRun]) -> Result<(), Errno> {
    let whole = |value: u64| value.is_multiple_of(PAGE_SIZE as u64);
    let fits = runs.iter().all(|run| {
        let len = usize::try_from(run.len).ok();
        whole(run.addr)
            && whole(run.len)
            && len.is_some_and(|len| {
                GuestMemory::check_range(
                    memory,
                    GuestAddress(run.addr),
                    len,
                    Permissions::ReadWrite,
                )
            })
    });
    fits.then_some(()).ok_or(Errno::EINVAL)
}

/// # Errors
///
/// Fails with `EFAULT` for bytes that do not lie in one mapping.
pub fn guest_mapping(
    memory: &GuestMemoryMmap,
    addr: u64,
    len: usize,
) -> Result<(Arc<MmapRegion>, usize), Errno> {
    let region = memory
        .find_region(GuestAddress(addr))
        .ok_or(Errno::EFAULT)?;
    let offset = usize::try_from(addr - region.start_addr().0).map_err(|_| Errno::EFAULT)?;
    let region_len = usize::try_from(region.len()).map_err(|_| Errno::EFAULT)?;
    if offset.checked_add(len).is_none_or(|end| end > region_len) {
        return Err(Errno::EFAULT);
    }
    Ok((region.get_mmap(), offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bytes_of_an_object_lie_in_the_runs_in_order() {
        let runs = Runs::new(vec![
            PageRun {
                addr: 0x5000,
                len: 0x1000,
            },
            PageRun {
                addr: 0x1000,
                len: 0x2000,
            },
            PageRun {
                addr: 0x9000,
                len: 0x1000,
            },
        ]);
        assert_eq!(runs.places(8, 8), Ok(vec![(0x5008, 0..8)]));
        assert_eq!(
            runs.places(0xff0, 0x20),
            Ok(vec![(0x5ff0, 0..0x10), (0x1000, 0x10..0x20)])
        );
        assert_eq!(runs.places(0x1000, 0x10), Ok(vec![(0x1000, 0..0x10)]));
        assert_eq!(runs.places(0x2ff8, 8), Ok(vec![(0x2ff8, 0..8)]));
        assert_eq!(
            runs.places(0x2ff8, 0x1008),
            Ok(vec![(0x2ff8, 0..8), (0x9000, 8..0x1008)])
        );
        assert_eq!(runs.places(0x3ff8, 8), Ok(vec![(0x9ff8, 0..8)]));
        assert_eq!(runs.places(0x3ff8, 9), Err(Errno::EIO));
        assert_eq!(runs.places(0x4000, 0), Ok(vec![]));
    }
}
