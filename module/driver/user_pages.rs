// SPDX-License-Identifier: GPL-2.0-only

use ftlproxy_core::walk::CallerMemory;
use ftlproxy_wire::pages::PageRun;
use kernel::alloc::KVVec;
use kernel::bindings;
use kernel::mm::Mm;
use kernel::page::{PAGE_SHIFT, PAGE_SIZE};
use kernel::prelude::*;
use kernel::sync::aref::ARef;

use crate::gem::add_run;
use crate::sys;

const PIN_BATCH: usize = 512;

pub(crate) struct UserPages {
    pages: KVVec<*mut sys::page>,
    memory: CallerMemory,
    mm: ARef<Mm>,
    counted: usize,
}

// SAFETY: the pins belong to the object alone, and any thread in process context may drop them.
unsafe impl Send for UserPages {}

// SAFETY: the pages are only read through shared references.
unsafe impl Sync for UserPages {}

impl UserPages {
    pub(crate) fn pin(memory: CallerMemory) -> Result<UserPages> {
        let counted = usize::try_from(memory.pages().get()).map_err(|_| ENOMEM)?;
        let addr = usize::try_from(memory.addr()).map_err(|_| EFAULT)?;
        let size = usize::try_from(memory.size()).map_err(|_| EFAULT)?;
        if addr.checked_add(size).is_none() {
            return Err(EFAULT);
        }
        let mm = ARef::<Mm>::from(&**kernel::current!().mm().ok_or(EFAULT)?);
        // SAFETY: the address space is valid while the reference exists.
        let charged = unsafe { sys::ftlproxy_charge_pinned(mm.as_raw(), counted) };
        kernel::error::to_result(charged)?;
        let mut pinned = UserPages {
            pages: KVVec::new(),
            memory,
            mm,
            counted,
        };
        let write = if memory.writable() {
            bindings::FOLL_WRITE
        } else {
            0
        };
        while pinned.pages.len() < counted {
            let done = pinned.pages.len();
            let start = addr + (done << PAGE_SHIFT);
            pin_batch(
                start,
                counted - done,
                bindings::FOLL_LONGTERM | write,
                &mut pinned.pages,
            )?;
        }
        Ok(pinned)
    }

    pub(crate) fn memory(&self) -> CallerMemory {
        self.memory
    }

    pub(crate) fn current(&self, first: usize, count: usize) -> Result<bool> {
        let end = first.checked_add(count).ok_or(EINVAL)?;
        let expected = self.pages.get(first..end).ok_or(EINVAL)?;
        let addr = usize::try_from(self.memory.addr()).map_err(|_| EINVAL)?;
        let mut found = KVVec::new();
        let mut done = 0;
        while done < count {
            found.clear();
            let start = addr + ((first + done) << PAGE_SHIFT);
            let got = pin_batch(start, count - done, 0, &mut found)?;
            let same = expected.get(done..done + got) == Some(&found[..]);
            // SAFETY: the pages in `found` are pinned, by this call alone.
            unsafe { bindings::unpin_user_pages(found.as_mut_ptr(), got) };
            if !same {
                return Ok(false);
            }
            done += got;
        }
        Ok(true)
    }

    pub(crate) fn runs(&self) -> Result<KVVec<PageRun>> {
        let mut runs = KVVec::new();
        let len = u64::try_from(PAGE_SIZE).map_err(|_| EINVAL)?;
        for page in self.pages.iter() {
            // SAFETY: the page is pinned.
            let pfn = unsafe { sys::ftlproxy_page_to_pfn(*page) };
            let pfn = u64::try_from(pfn).map_err(|_| EINVAL)?;
            let run = PageRun {
                addr: pfn << PAGE_SHIFT,
                len,
            };
            add_run(&mut runs, run)?;
        }
        Ok(runs)
    }
}

fn pin_batch(
    start: usize,
    count: usize,
    flags: u32,
    pages: &mut KVVec<*mut sys::page>,
) -> Result<usize> {
    let batch = count.min(PIN_BATCH);
    pages.reserve(batch, GFP_KERNEL)?;
    let room = pages.spare_capacity_mut().as_mut_ptr().cast();
    let wanted = c_int::try_from(batch).map_err(|_| EINVAL)?;
    // SAFETY: the vector has room for `batch` pages after its last one.
    let got = unsafe { bindings::pin_user_pages_fast(start, wanted, flags, room) };
    match usize::try_from(got) {
        Ok(0) => Err(EFAULT),
        Ok(got) => {
            // SAFETY: the call wrote `got` pages, at most `batch`, into the room.
            unsafe { pages.inc_len(got) };
            Ok(got)
        }
        Err(_) => Err(Error::from_errno(got)),
    }
}

impl Drop for UserPages {
    fn drop(&mut self) {
        // SAFETY: the pages are pinned, by `UserPages::pin` alone, and nothing accesses them
        // through the object any more.
        unsafe {
            bindings::unpin_user_pages_dirty_lock(
                self.pages.as_mut_ptr(),
                self.pages.len(),
                self.memory.writable(),
            )
        };
        // SAFETY: the address space is valid while the reference exists, and `pin` charged
        // `counted` pages to it.
        unsafe { sys::ftlproxy_uncharge_pinned(self.mm.as_raw(), self.counted) };
    }
}
