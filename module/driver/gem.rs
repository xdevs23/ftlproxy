// SPDX-License-Identifier: GPL-2.0-only

use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicU64, Ordering};

use ftlproxy_core::drm::{close_object, GemCloseArgs, GEM_CLOSE};
use ftlproxy_core::walk::{CallerMemory, Residence};
use ftlproxy_guest::{shared, Shared};
use ftlproxy_wire::pages::PageRun;
use ftlproxy_wire::session::{ObjectId, Watch};
use ftlproxy_wire::{call_len, called_len, Call, Errno, Request, SessionId, SessionObject};
use kernel::alloc::KVVec;
use kernel::new_mutex;
use kernel::page::{PAGE_SHIFT, PAGE_SIZE};
use kernel::prelude::*;
use kernel::rbtree::{RBTree, RBTreeNodeReservation};
use kernel::sync::{Arc, Mutex};
use zerocopy::IntoBytes;

use crate::link::{Close, Link, Registered, ShmRegion};
use crate::sys;
use crate::user_pages::UserPages;

pub(crate) struct Pages {
    chunks: KVVec<Chunk>,
}

struct Chunk {
    page: NonNull<sys::page>,
    order: u32,
    first: usize,
}

// SAFETY: the pages belong to the object alone, and any thread may free them.
unsafe impl Send for Pages {}

// SAFETY: the pages are only read through shared references.
unsafe impl Sync for Pages {}

impl Pages {
    fn allocate(count: u64) -> Result<Pages> {
        let mut pages = Pages {
            chunks: KVVec::new(),
        };
        let mut first = 0;
        let mut left = count;
        // SAFETY: the shim has no precondition.
        let mut order = unsafe { sys::ftlproxy_max_order() };
        while left > 0 {
            // SAFETY: the shim has no precondition.
            if unsafe { sys::ftlproxy_yield_killed() } {
                return Err(EINTR);
            }
            // Not `ilog2`: objtool does not support its panic.
            order = order.min(u64::BITS - 1 - left.leading_zeros());
            pages.chunks.reserve(1, GFP_KERNEL)?;
            // SAFETY: the shim has no precondition.
            match NonNull::new(unsafe { sys::ftlproxy_alloc_chunk(order) }) {
                Some(page) => {
                    pages
                        .chunks
                        .push(Chunk { page, order, first }, GFP_KERNEL)?;
                    first += 1 << order;
                    left -= 1 << order;
                }
                None if order == 0 => return Err(ENOMEM),
                None => order -= 1,
            }
        }
        Ok(pages)
    }

    fn pfn(&self, index: usize) -> Option<(usize, usize)> {
        let after = self.chunks.partition_point(|chunk| chunk.first <= index);
        let chunk = self.chunks.get(after.checked_sub(1)?)?;
        let skipped = index.checked_sub(chunk.first)?;
        let left = (1usize << chunk.order).checked_sub(skipped)?;
        if left == 0 {
            return None;
        }
        // SAFETY: the chunk is allocated as long as the pages.
        let pfn = unsafe { sys::ftlproxy_page_to_pfn(chunk.page.as_ptr()) };
        Some((pfn + skipped, left))
    }

    fn runs(&self) -> Result<KVVec<PageRun>> {
        let mut runs = KVVec::new();
        for chunk in self.chunks.iter() {
            // SAFETY: the chunk is allocated as long as the pages.
            let pfn = unsafe { sys::ftlproxy_page_to_pfn(chunk.page.as_ptr()) };
            let run = PageRun {
                addr: u64::try_from(pfn).map_err(|_| EINVAL)? << PAGE_SHIFT,
                len: u64::try_from(PAGE_SIZE).map_err(|_| EINVAL)? << chunk.order,
            };
            add_run(&mut runs, run)?;
        }
        Ok(runs)
    }
}

pub(crate) fn add_run(runs: &mut KVVec<PageRun>, run: PageRun) -> Result {
    match runs.last_mut() {
        Some(last) if last.addr + last.len == run.addr => last.len += run.len,
        _ => runs.push(run, GFP_KERNEL)?,
    }
    Ok(())
}

impl Drop for Pages {
    fn drop(&mut self) {
        for chunk in self.chunks.iter() {
            // SAFETY: the chunk was allocated with its order, and nothing maps it any more.
            unsafe { sys::__free_pages(chunk.page.as_ptr(), chunk.order) };
        }
    }
}

#[repr(C)]
struct Object {
    gem: sys::drm_gem_object,
    place: Place,
    link: Arc<Link>,
    backend: Option<SessionObject>,
    node: Option<RBTreeNodeReservation<SessionObject, Registered>>,
    close: Close,
    used: Arc<AtomicU64>,
}

enum Place {
    GuestRam(KBox<Pages>),
    CallerPages(KBox<CallerPages>),
    Host(Pin<KBox<Mutex<Mapping>>>),
}

struct CallerPages {
    pages: UserPages,
    objects: Option<Arc<CallerObjects>>,
}

#[pin_data]
pub(crate) struct CallerObjects {
    #[pin]
    tree: Mutex<RBTree<u64, CallerEntry>>,
}

#[derive(Clone, Copy, PartialEq)]
struct CallerEntry(NonNull<Object>);

// SAFETY: the entry is used only under the lock of its tree, while its object exists.
unsafe impl Send for CallerEntry {}

impl CallerEntry {
    /// # Safety
    ///
    /// The object exists: the caller has the lock of the tree that the entry is in.
    unsafe fn get(self) -> Option<ObjectRef> {
        // SAFETY: the caller vouches for the object.
        let got = unsafe { sys::ftlproxy_gem_get_unless_zero(&raw mut (*self.0.as_ptr()).gem) };
        got.then_some(ObjectRef(self.0))
    }
}

impl CallerObjects {
    pub(crate) fn new() -> Result<Arc<CallerObjects>> {
        let objects = pin_init!(CallerObjects {
            tree <- new_mutex!(RBTree::new()),
        });
        Arc::pin_init(objects, GFP_KERNEL)
    }

    pub(crate) fn sharing(
        &self,
        memory: CallerMemory,
        session: Option<SessionId>,
    ) -> Result<Option<(ObjectRef, Shared)>> {
        let end = memory.addr().checked_add(memory.size()).ok_or(EFAULT)?;
        loop {
            let Some((start, object)) = self.last_before(end) else {
                return Ok(None);
            };
            let pages = &object.caller_pages().ok_or(EINVAL)?.pages;
            let of_object = pages.memory();
            let Some(shared) = shared(of_object.addr(), of_object.size(), memory) else {
                return Ok(None);
            };
            let first = usize::try_from(shared.offset >> PAGE_SHIFT).map_err(|_| EINVAL)?;
            let count = usize::try_from(shared.len >> PAGE_SHIFT).map_err(|_| EINVAL)?;
            if object.id(session).is_ok() && pages.current(first, count)? {
                return Ok(Some((object, shared)));
            }
            self.forget(start, object.0);
        }
    }

    pub(crate) fn value_at(&self, addr: u64) -> Option<(ObjectRef, u64)> {
        let (start, object) = self.last_before(addr.checked_add(1)?)?;
        let pages = &object.caller_pages()?.pages;
        let offset = addr.checked_sub(start)?;
        if !Watch::fits(offset, pages.memory().size()) {
            return None;
        }
        let page = usize::try_from(offset >> PAGE_SHIFT).ok()?;
        let current = pages.current(page, 1).ok()?;
        current.then_some((object, offset))
    }

    fn last_before(&self, end: u64) -> Option<(u64, ObjectRef)> {
        let mut tree = self.tree.lock();
        loop {
            let (start, entry) = match tree.cursor_lower_bound(&end) {
                Some(cursor) => cursor.peek_prev().map(|(start, entry)| (*start, *entry)),
                None => tree.cursor_back().map(|cursor| {
                    let (start, entry) = cursor.current();
                    (*start, *entry)
                }),
            }?;
            // SAFETY: the object exists, since the lock of the tree is held.
            match unsafe { entry.get() } {
                Some(object) => return Some((start, object)),
                None => {
                    tree.remove(&start);
                }
            }
        }
    }

    fn forget(&self, start: u64, object: NonNull<Object>) {
        let mut tree = self.tree.lock();
        if tree.get(&start) == Some(&CallerEntry(object)) {
            tree.remove(&start);
        }
    }
}

pub(crate) struct NewCallerObject {
    object: ObjectRef,
    memory: CallerMemory,
    among: Option<(Arc<CallerObjects>, RBTreeNodeReservation<u64, CallerEntry>)>,
}

impl NewCallerObject {
    /// # Safety
    ///
    /// `drm` is a valid device of the driver.
    pub(crate) unsafe fn new(
        drm: *mut sys::drm_device,
        pages: UserPages,
        objects: &Arc<CallerObjects>,
        link: Arc<Link>,
        used: Arc<AtomicU64>,
    ) -> Result<NewCallerObject> {
        let memory = pages.memory();
        let among = if memory.writable() {
            Some((objects.clone(), RBTreeNodeReservation::new(GFP_KERNEL)?))
        } else {
            None
        };
        let objects = among.as_ref().map(|(objects, _)| objects.clone());
        let place = Place::CallerPages(KBox::new(CallerPages { pages, objects }, GFP_KERNEL)?);
        // SAFETY: the caller vouches for the device.
        let object = unsafe { ObjectRef::with_place(drm, memory.size(), place, link, used) }?;
        Ok(NewCallerObject {
            object,
            memory,
            among,
        })
    }

    pub(crate) fn created(self, session: SessionId, id: ObjectId) -> (CallerMemory, ObjectRef) {
        let NewCallerObject {
            mut object,
            memory,
            among,
        } = self;
        // SAFETY: the object is the call's alone until here.
        unsafe { object.created(session, id) };
        if let Some((objects, room)) = among {
            let mut tree = objects.tree.lock();
            let _overlapping = tree.insert(room.into_node(memory.addr(), CallerEntry(object.0)));
        }
        (memory, object)
    }
}

struct Mapping {
    offset: Option<u64>,
    releases: u64,
}

pub(crate) struct RegisteredObject(NonNull<Object>);

// SAFETY: the link uses the object only under its lock, while the object is registered.
unsafe impl Send for RegisteredObject {}

pub(crate) struct ObjectRef(NonNull<Object>);

// SAFETY: the DRM core counts the references of an object atomically, and any thread may drop
// the last one.
unsafe impl Send for ObjectRef {}

impl ObjectRef {
    /// # Safety
    ///
    /// `drm` is a valid device of the driver.
    pub(crate) unsafe fn new(
        drm: *mut sys::drm_device,
        size: u64,
        residence: Residence,
        link: Arc<Link>,
        used: Arc<AtomicU64>,
    ) -> Result<ObjectRef> {
        let place = match residence {
            Residence::GuestRam => {
                Place::GuestRam(KBox::new(Pages::allocate(size >> PAGE_SHIFT)?, GFP_KERNEL)?)
            }
            Residence::Host => {
                let mapping = Mapping {
                    offset: None,
                    releases: 0,
                };
                Place::Host(KBox::pin_init(new_mutex!(mapping), GFP_KERNEL)?)
            }
        };
        // SAFETY: the caller vouches for the device.
        unsafe { ObjectRef::with_place(drm, size, place, link, used) }
    }

    /// # Safety
    ///
    /// `drm` is a valid device of the driver.
    unsafe fn with_place(
        drm: *mut sys::drm_device,
        size: u64,
        place: Place,
        link: Arc<Link>,
        used: Arc<AtomicU64>,
    ) -> Result<ObjectRef> {
        let len = usize::try_from(size).map_err(|_| ENOMEM)?;
        let close = link.prepare_close(CLOSE_LEN, CLOSED_LEN)?;
        let object = KBox::new(
            Object {
                gem: pin_init::zeroed(),
                place,
                link,
                backend: None,
                node: Some(RBTreeNodeReservation::new(GFP_KERNEL)?),
                close,
                used,
            },
            GFP_KERNEL,
        )?;
        let object = KBox::into_raw(object);
        // SAFETY: the object is new, its size is whole pages, and its device valid. From here on
        // the reference count of the object owns its memory, which `free` releases.
        unsafe {
            (*object).gem.funcs = &raw const FUNCS.0;
            sys::drm_gem_private_object_init(drm, &raw mut (*object).gem, len);
            if let Place::GuestRam(_) = (*object).place {
                (*object).used.fetch_add(size, Ordering::Relaxed);
            }
            Ok(ObjectRef(NonNull::new_unchecked(object)))
        }
    }

    pub(crate) fn runs(&self) -> Option<Result<KVVec<PageRun>>> {
        match &self.object().place {
            Place::GuestRam(pages) => Some(pages.runs()),
            Place::CallerPages(_) | Place::Host(_) => None,
        }
    }

    fn caller_pages(&self) -> Option<&CallerPages> {
        match &self.object().place {
            Place::CallerPages(pages) => Some(pages),
            Place::GuestRam(_) | Place::Host(_) => None,
        }
    }

    /// # Safety
    ///
    /// Nothing else refers to the object yet.
    pub(crate) unsafe fn created(&mut self, session: SessionId, id: ObjectId) {
        let pointer = self.0;
        // SAFETY: nothing else refers to the object, so its backend object is the reference's to
        // set.
        let object = unsafe { self.0.as_mut() };
        let backend = SessionObject {
            session,
            object: id,
        };
        object.backend = Some(backend);
        if let Some(node) = object.node.take() {
            let registered = Registered::new(RegisteredObject(pointer));
            object.link.register(node.into_node(backend, registered));
        }
    }

    /// # Safety
    ///
    /// `file` is a valid file of the device of the object.
    pub(crate) unsafe fn handle(&self, file: *mut sys::drm_file) -> Result<u32> {
        let mut handle = 0;
        // SAFETY: the file and the object are valid.
        let created = unsafe { sys::drm_gem_handle_create(file, self.gem(), &mut handle) };
        kernel::error::to_result(created)?;
        Ok(handle)
    }

    /// # Safety
    ///
    /// `file` is a valid file of a device of the driver.
    pub(crate) unsafe fn lookup(file: *mut sys::drm_file, handle: u32) -> Result<ObjectRef, Errno> {
        // SAFETY: the file is valid; the lookup takes a reference of the object.
        let gem = unsafe { sys::drm_gem_object_lookup(file, handle) };
        let gem = NonNull::new(gem).ok_or(Errno::ENOENT)?;
        // SAFETY: the object is valid. The device creates no other kind of object, and imports
        // none from other drivers, so every object of its files is an `Object`.
        if unsafe { gem.as_ref() }.funcs != &raw const FUNCS.0 {
            // SAFETY: the lookup took the reference.
            unsafe { sys::drm_gem_object_put(gem.as_ptr()) };
            return Err(Errno::EINVAL);
        }
        Ok(ObjectRef(gem.cast()))
    }

    pub(crate) fn id(&self, session: Option<SessionId>) -> Result<ObjectId, Errno> {
        match self.object().backend {
            Some(backend) if Some(backend.session) == session => Ok(backend.object),
            _ => Err(Errno::EINVAL),
        }
    }

    pub(crate) fn backend(&self) -> Option<SessionObject> {
        self.object().backend
    }

    pub(crate) fn mmap_offset(&self) -> Result<u64> {
        let gem = self.gem();
        // SAFETY: the object is valid; the offset remains valid until the object is released.
        kernel::error::to_result(unsafe { sys::drm_gem_create_mmap_offset(gem) })?;
        // SAFETY: the offset node was set up above.
        Ok(unsafe { sys::drm_vma_node_offset_addr(&raw mut (*gem).vma_node) })
    }

    pub(crate) fn mapped(addr: u64) -> Option<(ObjectRef, u64)> {
        let addr = usize::try_from(addr).ok()?;
        let mut offset = 0;
        // SAFETY: the call takes a reference of the object that it returns, which the `ObjectRef`
        // owns. Every mapping with the operations of the driver maps an `Object`.
        let gem = unsafe { sys::ftlproxy_vma_object(addr, &raw const VM_OPS.0, &mut offset) };
        let object = ObjectRef(NonNull::new(gem)?.cast());
        let size = u64::try_from(object.object().gem.size).ok()?;
        Watch::fits(offset, size).then_some((object, offset))
    }

    fn object(&self) -> &Object {
        // SAFETY: the object lives while the reference exists.
        unsafe { self.0.as_ref() }
    }

    fn gem(&self) -> *mut sys::drm_gem_object {
        // SAFETY: the object is valid, and its GEM part is at its start.
        unsafe { &raw mut (*self.0.as_ptr()).gem }
    }
}

impl Clone for ObjectRef {
    fn clone(&self) -> ObjectRef {
        // SAFETY: `self` exists for the whole call, so the object is valid while the call takes
        // another reference of it.
        unsafe { sys::drm_gem_object_get(self.gem()) };
        ObjectRef(self.0)
    }
}

impl PartialEq for ObjectRef {
    fn eq(&self, other: &ObjectRef) -> bool {
        self.0 == other.0
    }
}

impl Drop for ObjectRef {
    fn drop(&mut self) {
        // SAFETY: the reference is one of the object's.
        unsafe { sys::drm_gem_object_put(self.gem()) };
    }
}

const CLOSE_LEN: usize = call_len(size_of::<GemCloseArgs>(), 0, 0);

const CLOSED_LEN: usize = called_len(size_of::<GemCloseArgs>(), 0);

fn close_request(session: SessionId, args: &GemCloseArgs) -> Request<&[u8]> {
    Request::Call(Call {
        session,
        nr: GEM_CLOSE,
        args: args.as_bytes(),
        segments: &[],
        pages: &[],
    })
}

#[repr(transparent)]
struct Table<T>(T);

// SAFETY: the table is never written.
unsafe impl<T> Sync for Table<T> {}

static FUNCS: Table<sys::drm_gem_object_funcs> = Table(sys::drm_gem_object_funcs {
    free: Some(free),
    mmap: Some(mmap),
    vm_ops: &raw const VM_OPS.0,
    ..pin_init::zeroed()
});

static VM_OPS: Table<sys::vm_operations_struct> = Table(sys::vm_operations_struct {
    open: Some(sys::drm_gem_vm_open),
    close: Some(sys::drm_gem_vm_close),
    fault: Some(fault),
    ..pin_init::zeroed()
});

type Mmap = unsafe extern "C" fn(*mut sys::drm_gem_object, *mut sys::vm_area_struct) -> c_int;

enum Mappable<'a> {
    Pages(&'a Pages),
    Frames(&'a Mutex<Mapping>),
}

impl Place {
    fn mappable(&self) -> Option<Mappable<'_>> {
        match self {
            Place::GuestRam(pages) => Some(Mappable::Pages(pages)),
            Place::Host(mapping) => Some(Mappable::Frames(mapping)),
            Place::CallerPages(_) => None,
        }
    }
}

impl Mappable<'_> {
    fn mmap(&self) -> Mmap {
        match self {
            Mappable::Pages(_) => sys::ftlproxy_gem_mmap_pages,
            Mappable::Frames(_) => sys::ftlproxy_gem_mmap_frames,
        }
    }
}

unsafe extern "C" fn mmap(gem: *mut sys::drm_gem_object, vma: *mut sys::vm_area_struct) -> c_int {
    // SAFETY: the DRM core maps a valid object of the device, which is an `Object`.
    let Some(mappable) = (unsafe { (*gem.cast::<Object>()).place.mappable() }) else {
        return EINVAL.to_errno();
    };
    // SAFETY: the object and the mapping are valid.
    unsafe { mappable.mmap()(gem, vma) }
}

const SIGBUS: sys::vm_fault_t = sys::vm_fault_reason_VM_FAULT_SIGBUS as sys::vm_fault_t;

unsafe extern "C" fn fault(vmf: *mut sys::vm_fault) -> sys::vm_fault_t {
    // SAFETY: the kernel passes a valid fault of a mapping of an object, whose private data
    // `drm_gem_mmap_obj` set to the object; the object lives while the mapping exists.
    let (vma, pgoff, address, end, object) = unsafe {
        let fault = &(*vmf).__bindgen_anon_1;
        let object = &*(*fault.vma).vm_private_data.cast::<Object>();
        let end = (*fault.vma).__bindgen_anon_1.__bindgen_anon_1.vm_end;
        (fault.vma, fault.pgoff, fault.address, end, object)
    };
    // SAFETY: the object is valid, and its fake offset remains while it is mapped.
    let start = unsafe { sys::ftlproxy_gem_mmap_start((&raw const object.gem).cast_mut()) };
    let Some(page) = pgoff.checked_sub(start) else {
        return SIGBUS;
    };
    let room = end.saturating_sub(address) >> PAGE_SHIFT;
    let run = match object.place.mappable() {
        Some(Mappable::Pages(pages)) => pages.pfn(page),
        Some(Mappable::Frames(mapping)) => {
            // SAFETY: the fault is one of a mapping of the object, which is a page frame map.
            return unsafe { fault_host(vma, address, room, object, mapping, page) };
        }
        None => None,
    };
    let Some((pfn, left)) = run else {
        return SIGBUS;
    };
    let Ok(_resumed) = object.link.resumed(object.backend) else {
        return SIGBUS;
    };
    // SAFETY: the mapping is a mixed map, and the pages are the object's.
    unsafe { insert(sys::vmf_insert_mixed, vma, address, pfn, left.min(room)) }
}

/// # Safety
///
/// `vma` is a page frame map of the object that faults at `address`.
unsafe fn fault_host(
    vma: *mut sys::vm_area_struct,
    address: usize,
    room: usize,
    object: &Object,
    mapping: &Mutex<Mapping>,
    page: usize,
) -> sys::vm_fault_t {
    let (Some(region), Some(backend)) = (object.link.region(), object.backend) else {
        return SIGBUS;
    };
    loop {
        let mut state = mapping.lock();
        if state.offset.is_none() {
            let releases = state.releases;
            drop(state);
            let Ok(offset) = object.link.map_region(backend) else {
                return SIGBUS;
            };
            state = mapping.lock();
            if state.releases != releases {
                continue;
            }
            state.offset = Some(offset);
        }
        drop(state);
        let Ok(_resumed) = object.link.resumed(Some(backend)) else {
            return SIGBUS;
        };
        let state = mapping.lock();
        let Some(offset) = state.offset else {
            continue;
        };
        let Some((pfn, left)) = frames(region, offset, object, page) else {
            return SIGBUS;
        };
        // SAFETY: the caller vouches for the mapping, and the frames are the object's in the
        // shared memory region.
        return unsafe { insert(sys::vmf_insert_pfn, vma, address, pfn, left.min(room)) };
    }
}

fn frames(region: &ShmRegion, offset: u64, object: &Object, page: usize) -> Option<(usize, usize)> {
    let pages = object.gem.size >> PAGE_SHIFT;
    let left = pages.checked_sub(page).filter(|left| *left > 0)?;
    if offset.checked_add(object.gem.size as u64)? > region.len {
        return None;
    }
    let first = usize::try_from((region.addr + offset) >> PAGE_SHIFT).ok()?;
    Some((first.checked_add(page)?, left))
}

/// # Safety
///
/// `insert_one` fits the mapping, and the `count` pages from `address` on lie in it, each with the
/// frame of the object that the mapping maps there.
unsafe fn insert(
    insert_one: unsafe extern "C" fn(*mut sys::vm_area_struct, usize, usize) -> sys::vm_fault_t,
    vma: *mut sys::vm_area_struct,
    address: usize,
    pfn: usize,
    count: usize,
) -> sys::vm_fault_t {
    // SAFETY: the caller vouches for the first page.
    let hit = unsafe { insert_one(vma, address, pfn) };
    for next in 1..count {
        // SAFETY: the caller vouches for the pages.
        unsafe { insert_one(vma, address + (next << PAGE_SHIFT), pfn + next) };
    }
    hit
}

impl RegisteredObject {
    /// # Safety
    ///
    /// The object is registered, as it is until its release removes it from the registry while
    /// the link is locked, which the caller has locked.
    pub(crate) unsafe fn unmap(&self) {
        // SAFETY: the object is valid while it is registered.
        let object = unsafe { self.0.as_ref() };
        if let Place::Host(mapping) = &object.place {
            let mut state = mapping.lock();
            state.offset = None;
            state.releases = state.releases.wrapping_add(1);
            // SAFETY: the object is valid, and so is its device.
            unsafe { sys::ftlproxy_gem_unmap_user((&raw const object.gem).cast_mut()) };
        }
    }

    /// # Safety
    ///
    /// As for [`RegisteredObject::unmap`].
    pub(crate) unsafe fn zap(&self) {
        // SAFETY: the object is valid while it is registered, and so is its device.
        unsafe { sys::ftlproxy_gem_unmap_user((&raw const self.0.as_ref().gem).cast_mut()) };
    }
}

unsafe extern "C" fn free(gem: *mut sys::drm_gem_object) {
    let object = gem.cast::<Object>();
    // SAFETY: the object is an `Object` from `ObjectRef::with_place`, and this is its release. It
    // leaves the registry of its link and the objects of memory of the caller of its file first.
    // Its parts are read out once each, and its memory is freed without them.
    let (size, place, link, backend, node, close, used) = unsafe {
        if let Some(backend) = (*object).backend {
            (*object).link.unregister(backend);
        }
        if let Place::CallerPages(pages) = &(*object).place {
            if let Some(objects) = &pages.objects {
                let start = pages.pages.memory().addr();
                objects.forget(start, NonNull::new_unchecked(object));
            }
        }
        sys::drm_gem_object_release(gem);
        let parts = (
            (*gem).size,
            ptr::read(&raw const (*object).place),
            ptr::read(&raw const (*object).link),
            ptr::read(&raw const (*object).backend),
            ptr::read(&raw const (*object).node),
            ptr::read(&raw const (*object).close),
            ptr::read(&raw const (*object).used),
        );
        drop(KBox::<MaybeUninit<Object>>::from_raw(object.cast()));
        parts
    };
    drop(node);
    let held: Option<KBox<dyn Send>> = match place {
        Place::GuestRam(pages) => {
            used.fetch_sub(size as u64, Ordering::Relaxed);
            Some(pages)
        }
        Place::CallerPages(pages) => Some(pages),
        Place::Host(_) => None,
    };
    match backend {
        Some(SessionObject { session, object }) => {
            let args = close_object(object);
            let request = close_request(session, &args);
            link.send_close(close, &request, held);
        }
        None => link.cancel_close(close),
    }
}
