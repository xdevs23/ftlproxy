// SPDX-License-Identifier: GPL-2.0-only

//! The mappings of the files of a character device. A file maps the host file of its session from
//! its start, which the backend maps into the shared memory region until the last mapping of the
//! file goes. The host kernel decides whether the mapping writes, and the vendor what memory it
//! maps.

use core::ffi::c_void;
use core::ptr::NonNull;

use ftlproxy_core::character::Memory;
use ftlproxy_wire::{Request, SessionId, REPLY_LEN, UNMAP_FILE_LEN};
use kernel::error::to_result;
use kernel::page::PAGE_SHIFT;
use kernel::prelude::*;

use super::file::CharacterFile;
use crate::errno::error;
use crate::forward::session_of;
use crate::frame_fault::{insert, SIGBUS};
use crate::link::Close;
use crate::region::{Caching, Placed, ShmRegion};
use crate::static_ops::StaticOps;
use crate::sys;

/// What the mappings of a file keep, which its mmaps and the removals of its mappings change one
/// at a time.
#[derive(Default)]
pub(super) struct FileMaps {
    vmas: usize,
    registration: Option<Registration>,
}

/// The registration of a file with its link, from its first mmap until it closes.
struct Registration {
    session: SessionId,
    unmap: Option<Close>,
}

/// Where the host file of a file lies, which the link forgets when the session of the file or the
/// region ends.
#[derive(Default)]
pub(super) struct FilePlace {
    mapped: Option<Mapped>,
    detaches: u64,
}

struct Mapped {
    placed: Placed,
    writable: bool,
}

/// A file of a character device that the link takes the mappings of away when the session of the
/// file or the shared memory region ends.
pub(crate) struct RegisteredFile(NonNull<CharacterFile>);

// SAFETY: the link uses the file only under its lock, while the file is registered.
unsafe impl Send for RegisteredFile {}

impl RegisteredFile {
    /// Forgets where the host file lies, so that faults of the mappings of the file fail, and
    /// returns it for dropping once faults finish and the mappings are zapped.
    ///
    /// # Safety
    ///
    /// The file is registered, as it is until its release unregisters it, and the link is locked.
    pub(crate) unsafe fn detach(&self) -> Option<Placed> {
        // SAFETY: the caller vouches that the file is registered, so its release has not run.
        let file = unsafe { self.0.as_ref() };
        let mut place = file.place.lock();
        place.detaches = place.detaches.wrapping_add(1);
        place.mapped.take().map(|mapped| mapped.placed)
    }

    /// Removes every page of the mappings of the file from the page tables.
    ///
    /// # Safety
    ///
    /// As for [`RegisteredFile::detach`].
    pub(crate) unsafe fn zap(&self) {
        // SAFETY: the file is registered, so its release has not run.
        let address_space = unsafe { self.0.as_ref() }.inode.address_space();
        // SAFETY: the address space is the one of the mappings of the file, which its inode keeps.
        unsafe { sys::unmap_mapping_range(address_space, 0, 0, 1) };
    }
}

impl CharacterFile {
    /// Maps the host file of the session of the file into `vma`, a new mapping of the file.
    pub(super) fn mmap(&self, vma: *mut sys::vm_area_struct) -> Result {
        let forwarding = &self.forwarding;
        let caching = match forwarding.maps {
            Memory::Nothing => return Err(ENODEV),
            Memory::System => Caching::WriteCombined,
            Memory::Device => Caching::Uncached,
        };
        let link = &*forwarding.link;
        let region = link.region().ok_or(ENODEV)?;
        // SAFETY: the kernel passes a new mapping of the file, which it holds while it maps it.
        let (pgoff, start, end) = unsafe {
            let bounds = &(*vma).__bindgen_anon_1.__bindgen_anon_1;
            ((*vma).vm_pgoff, bounds.vm_start, bounds.vm_end)
        };
        if pgoff != 0 {
            return Err(EINVAL);
        }
        let len = u64::try_from(end - start).map_err(|_| EINVAL)?;
        let write_combined = matches!(caching, Caching::WriteCombined);
        // SAFETY: as above.
        to_result(unsafe { sys::ftlproxy_character_mmap_frames(vma, write_combined) })?;
        let session = session_of(link, forwarding.file, &self.session).map_err(error)?;
        let mut maps = self.maps.lock();
        let kept = self
            .place
            .lock()
            .mapped
            .as_ref()
            .map(|mapped| (mapped.placed.len(), mapped.writable));
        let writable = match kept {
            Some((kept, writable)) if len <= kept => writable,
            Some(_) => return Err(EBUSY),
            None => self.map_host(&mut maps, region, session, len, caching)?,
        };
        if !writable {
            // SAFETY: as above.
            unsafe { sys::ftlproxy_character_mmap_read_only(vma, write_combined) };
        }
        // SAFETY: as above. The file outlives the mapping, which holds it open.
        unsafe {
            (*vma).vm_ops = &raw const VM_OPS.0;
            (*vma).vm_private_data = core::ptr::from_ref(self).cast_mut().cast::<c_void>();
        }
        maps.vmas += 1;
        Ok(())
    }

    /// Asks the backend to map the first `len` bytes of the host file into the region, and tells
    /// whether the host maps them for writes.
    fn map_host(
        &self,
        maps: &mut FileMaps,
        region: &ShmRegion,
        session: SessionId,
        len: u64,
        caching: Caching,
    ) -> Result<bool> {
        let link = &*self.forwarding.link;
        let registration = match &mut maps.registration {
            Some(registration) => registration,
            unregistered @ None => {
                link.register_file(session, RegisteredFile(NonNull::from(self)))?;
                unregistered.insert(Registration {
                    session,
                    unmap: None,
                })
            }
        };
        if registration.unmap.is_none() {
            registration.unmap = Some(link.prepare_close(UNMAP_FILE_LEN, REPLY_LEN)?);
        }
        let detaches = self.place.lock().detaches;
        let mapped = link.map_file(session, len).and_then(|(offset, writable)| {
            let mut place = self.place.lock();
            if place.detaches != detaches {
                return Err(ECANCELED);
            }
            let placed = region.place(offset, len, caching).inspect_err(|error| {
                if *error != ENOMEM {
                    pr_err!(
                        "cannot place file of session {} ({len} bytes at {offset:#x}) in the \
                         shared memory region: {error:?}\n",
                        session.0
                    );
                }
            })?;
            place.mapped = Some(Mapped { placed, writable });
            Ok(writable)
        });
        if mapped.is_err() {
            self.unmap_host(registration);
        }
        mapped
    }

    /// Asks the backend to remove the mapping of the host file from the region, which no mapping
    /// of the file uses.
    fn unmap_host(&self, registration: &mut Registration) {
        if let Some(unmap) = registration.unmap.take() {
            let request = Request::UnmapFile {
                session: registration.session,
            };
            self.forwarding.link.send_close(unmap, &request, None);
        }
    }

    /// Unregisters the file from its link as it closes, which ends its session and with it the
    /// mapping of its host file.
    pub(super) fn unregister(&self) {
        let Some(Registration { session, unmap }) = self.maps.lock().registration.take() else {
            return;
        };
        let link = &self.forwarding.link;
        link.unregister_file(session);
        if let Some(unmap) = unmap {
            link.cancel_close(unmap);
        }
    }

    fn vma_opened(&self) {
        self.maps.lock().vmas += 1;
    }

    fn vma_closed(&self) {
        let mut maps = self.maps.lock();
        maps.vmas -= 1;
        if maps.vmas > 0 {
            return;
        }
        drop(self.place.lock().mapped.take());
        if let Some(registration) = &mut maps.registration {
            self.unmap_host(registration);
        }
    }

    fn fault(
        &self,
        page: usize,
        room: usize,
        vma: *mut sys::vm_area_struct,
        address: usize,
    ) -> sys::vm_fault_t {
        let link = &*self.forwarding.link;
        let resumed = loop {
            let seen = link.resumes();
            if let Some(resumed) = link.resumed_now(core::iter::empty()) {
                break resumed;
            }
            if link.wait_resumed(seen).is_err() {
                return SIGBUS;
            }
        };
        let run = self
            .place
            .lock()
            .mapped
            .as_ref()
            .and_then(|mapped| mapped.placed.frames(page));
        let Some((pfn, left)) = run else {
            return SIGBUS;
        };
        let fault = resumed.begin_fault();
        // SAFETY: the mapping is a page frame map of the file, whose host file lies at the frames
        // in the shared memory region, and the pages from `address` on lie in the mapping.
        let inserted = unsafe { insert(sys::vmf_insert_pfn, vma, address, pfn, left.min(room)) };
        drop(fault);
        inserted
    }
}

static VM_OPS: StaticOps<sys::vm_operations_struct> = StaticOps(sys::vm_operations_struct {
    open: Some(vma_open),
    close: Some(vma_close),
    fault: Some(fault),
    ..pin_init::zeroed()
});

/// # Safety
///
/// `vma` is a mapping of a file of a character device, whose private data the mmap of the file set
/// to the file, which lives while the mapping holds it open.
unsafe fn file_of<'a>(vma: *mut sys::vm_area_struct) -> &'a CharacterFile {
    // SAFETY: the caller vouches for the mapping.
    unsafe { &*(*vma).vm_private_data.cast::<CharacterFile>() }
}

unsafe extern "C" fn vma_open(vma: *mut sys::vm_area_struct) {
    // SAFETY: the kernel copies or splits a mapping of the file, whose operations are these.
    unsafe { file_of(vma) }.vma_opened();
}

unsafe extern "C" fn vma_close(vma: *mut sys::vm_area_struct) {
    // SAFETY: the kernel removes a mapping of the file, whose operations are these.
    unsafe { file_of(vma) }.vma_closed();
}

unsafe extern "C" fn fault(vmf: *mut sys::vm_fault) -> sys::vm_fault_t {
    // SAFETY: the kernel passes a valid fault of a mapping of the file, whose operations are these.
    let (vma, page, address, end, file) = unsafe {
        let fault = &(*vmf).__bindgen_anon_1;
        let end = (*fault.vma).__bindgen_anon_1.__bindgen_anon_1.vm_end;
        (
            fault.vma,
            fault.pgoff,
            fault.address,
            end,
            file_of(fault.vma),
        )
    };
    let room = end.saturating_sub(address) >> PAGE_SHIFT;
    file.fault(page, room, vma, address)
}
