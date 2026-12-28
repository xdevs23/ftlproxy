// SPDX-License-Identifier: GPL-2.0-only

//! The shared memory region of the device, into which the backend maps host memory, and the
//! ranges of it that mappings of the guest place.

use core::ptr::NonNull;

use ftlproxy_wire::SHM_ID;
use kernel::error::to_result;
use kernel::new_mutex;
use kernel::page::{PAGE_SHIFT, PAGE_SIZE};
use kernel::prelude::*;
use kernel::sync::Mutex;

use crate::sys;

pub(crate) struct ShmRegion {
    addr: u64,
    len: u64,
    typing: Pin<KBox<Mutex<Typing>>>,
}

enum Typing {
    Unset,
    WholeWriteCombined { _reservation: WcReservation },
    PerRange,
}

#[derive(Clone, Copy)]
enum Mode {
    WholeWriteCombined,
    PerRange,
}

struct WcReservation {
    addr: u64,
    len: u64,
}

impl WcReservation {
    /// # Safety
    ///
    /// `[addr, addr + len)` lies in the shared memory region, and no overlapping reservation is
    /// active for it.
    unsafe fn reserve(addr: u64, len: u64) -> Result<WcReservation> {
        // SAFETY: the caller vouches for the range.
        to_result(unsafe { sys::arch_io_reserve_memtype_wc(addr, len) })?;
        Ok(WcReservation { addr, len })
    }
}

impl Drop for WcReservation {
    fn drop(&mut self) {
        // SAFETY: `reserve` reserved the range.
        unsafe { sys::arch_io_free_memtype_wc(self.addr, self.len) };
    }
}

/// How the kernel caches the frames of a range of the region.
#[derive(Clone, Copy)]
pub(crate) enum Caching {
    WriteCombined,
    /// The range has no memory type of its own, which the kernel maps uncached, as
    /// `lookup_memtype` in arch/x86/mm/pat/memtype.c of Linux 7.3.5 does for I/O memory.
    Uncached,
}

/// A range of the region that host memory lies in, whose frames the kernel maps with its caching
/// while the range lives.
pub(crate) struct Placed {
    addr: u64,
    len: u64,
    _reservation: Option<WcReservation>,
}

impl ShmRegion {
    /// # Safety
    ///
    /// `vdev` is a valid device.
    pub(crate) unsafe fn find(vdev: NonNull<sys::virtio_device>) -> Result<Option<ShmRegion>> {
        let mut region: sys::virtio_shm_region = pin_init::zeroed();
        // SAFETY: the caller vouches for the device; the shim fills the region it is passed.
        if !unsafe { sys::ftlproxy_virtio_get_shm_region(vdev.as_ptr(), &mut region, SHM_ID) } {
            return Ok(None);
        }
        let typing = KBox::pin_init(new_mutex!(Typing::Unset), GFP_KERNEL)?;
        Ok(Some(ShmRegion {
            addr: region.addr,
            len: region.len,
            typing,
        }))
    }

    /// Chooses whole-region write-combining typing, or per-range typing when `maps_device_memory`
    /// is true. Must be called once before any range is placed.
    pub(crate) fn set_typing(&self, maps_device_memory: bool) -> Result {
        let mut typing = self.typing.lock();
        if !matches!(*typing, Typing::Unset) {
            return Err(EINVAL);
        }
        *typing = if maps_device_memory {
            Typing::PerRange
        } else {
            // SAFETY: the region has no per-range reservations yet because typing is still unset.
            let reservation = unsafe { WcReservation::reserve(self.addr, self.len) }?;
            Typing::WholeWriteCombined {
                _reservation: reservation,
            }
        };
        Ok(())
    }

    /// Places the `len` bytes from `offset` on, where the backend mapped host memory.
    pub(crate) fn place(&self, offset: u64, len: u64, caching: Caching) -> Result<Placed> {
        let page_mask = u64::try_from(PAGE_SIZE - 1).map_err(|_| EINVAL)?;
        if len == 0 || (offset & page_mask) != 0 || (len & page_mask) != 0 {
            return Err(EINVAL);
        }
        let end = offset.checked_add(len).ok_or(ERANGE)?;
        if end > self.len {
            return Err(ERANGE);
        }
        let mode = match &*self.typing.lock() {
            Typing::WholeWriteCombined { .. } => Mode::WholeWriteCombined,
            Typing::PerRange => Mode::PerRange,
            Typing::Unset => return Err(EINVAL),
        };
        let addr = self.addr.checked_add(offset).ok_or(ERANGE)?;
        let reservation = match (mode, caching) {
            (Mode::WholeWriteCombined, Caching::WriteCombined) => None,
            (Mode::WholeWriteCombined, Caching::Uncached) => return Err(EINVAL),
            (Mode::PerRange, Caching::WriteCombined) => {
                // SAFETY: the range lies in the region, whose ranges hold host memory one at a
                // time.
                Some(unsafe { WcReservation::reserve(addr, len) }?)
            }
            (Mode::PerRange, Caching::Uncached) => None,
        };
        Ok(Placed {
            addr,
            len,
            _reservation: reservation,
        })
    }
}

impl Placed {
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// The frame of the page `page` of the range, and how many pages of the range follow from it
    /// on.
    pub(crate) fn frames(&self, page: usize) -> Option<(usize, usize)> {
        let pages = usize::try_from(self.len >> PAGE_SHIFT).ok()?;
        let left = pages.checked_sub(page).filter(|left| *left > 0)?;
        let first = usize::try_from(self.addr >> PAGE_SHIFT).ok()?;
        Some((first.checked_add(page)?, left))
    }
}
