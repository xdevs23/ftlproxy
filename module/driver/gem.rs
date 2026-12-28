// SPDX-License-Identifier: GPL-2.0-only

use core::mem::MaybeUninit;
use core::ops::Deref;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ftlproxy_core::drm::{close_object, GemCloseArgs, GEM_CLOSE};
use ftlproxy_core::walk::{CallerMemory, ObjectFact, Residence};
use ftlproxy_guest::share::{Home, HomeList, Homes, Liveness};
use ftlproxy_guest::{shared, NewObject, Shared};
use ftlproxy_wire::pages::PageRun;
use ftlproxy_wire::session::{ObjectId, Watch};
use ftlproxy_wire::{
    call_len, called_len, Call, Errno, OutOfMemory, Request, SessionId, SessionObject,
};
use kernel::alloc::KVVec;
use kernel::new_mutex;
use kernel::page::{PAGE_SHIFT, PAGE_SIZE};
use kernel::prelude::*;
use kernel::rbtree::{RBTree, RBTreeNodeReservation};
use kernel::sync::{Arc, Mutex};
use zerocopy::IntoBytes;

use crate::drm;
use crate::errno::errno;
use crate::frame_fault::{insert, OOM, SIGBUS};
use crate::link::{Close, Link, Registered, Resumed};
use crate::region::{Caching, Placed};
use crate::static_ops::StaticOps;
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
    homes: Pin<KBox<Mutex<ObjectHomes>>>,
    created: Option<Kept>,
    used: Arc<AtomicU64>,
    session_lost: AtomicBool,
}

pub(crate) type ObjectHomes = Homes<HomeVec, Close>;

pub(crate) struct Kept {
    close: Close,
    pages: Option<KBox<dyn Send>>,
    node: Option<RBTreeNodeReservation<SessionObject, Registered>>,
}

pub(crate) struct HomeVec(KVec<Home<Kept>>);

impl Deref for HomeVec {
    type Target = [Home<Kept>];

    fn deref(&self) -> &[Home<Kept>] {
        &self.0
    }
}

impl HomeList for HomeVec {
    type Kept = Kept;

    fn push(&mut self, home: Home<Kept>) -> Result<(), (OutOfMemory, Home<Kept>)> {
        if self.0.reserve(1, GFP_KERNEL).is_err() {
            return Err((OutOfMemory, home));
        }
        self.0
            .push_within_capacity(home)
            .map_err(|full| (OutOfMemory, full.0))
    }
}

enum Place {
    GuestRam(Arc<Pages>),
    CallerPages(Arc<CallerPages>),
    Host(Pin<KBox<Mutex<Mapping>>>),
}

impl Place {
    fn keeper(&self) -> Result<Option<KBox<dyn Send>>> {
        Ok(match self {
            Place::GuestRam(pages) => Some(KBox::new(pages.clone(), GFP_KERNEL)?),
            Place::CallerPages(pages) => Some(KBox::new(pages.clone(), GFP_KERNEL)?),
            Place::Host(_) => None,
        })
    }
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
        let place = Place::CallerPages(Arc::new(CallerPages { pages, objects }, GFP_KERNEL)?);
        let new = NewObject {
            size: memory.size(),
            residence: Residence::GuestRam,
            export_refused: None,
        };
        // SAFETY: the caller vouches for the device.
        let object = unsafe { ObjectRef::with_place(drm, new, place, link, used) }?;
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
    mapped: Option<Mapped>,
    releases: u64,
    releasing: bool,
}

struct Mapped {
    home: SessionObject,
    placed: Placed,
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
        new: NewObject,
        link: Arc<Link>,
        used: Arc<AtomicU64>,
    ) -> Result<ObjectRef> {
        let place = match new.residence {
            Residence::GuestRam => Place::GuestRam(Arc::new(
                Pages::allocate(new.size >> PAGE_SHIFT)?,
                GFP_KERNEL,
            )?),
            Residence::Host => {
                let mapping = Mapping {
                    mapped: None,
                    releases: 0,
                    releasing: false,
                };
                Place::Host(KBox::pin_init(new_mutex!(mapping), GFP_KERNEL)?)
            }
        };
        // SAFETY: the caller vouches for the device.
        unsafe { ObjectRef::with_place(drm, new, place, link, used) }
    }

    /// # Safety
    ///
    /// `drm` is a valid device of the driver.
    unsafe fn with_place(
        drm: *mut sys::drm_device,
        new: NewObject,
        place: Place,
        link: Arc<Link>,
        used: Arc<AtomicU64>,
    ) -> Result<ObjectRef> {
        let len = usize::try_from(new.size).map_err(|_| ENOMEM)?;
        let first = KVec::with_capacity(1, GFP_KERNEL)?;
        let homes = Homes::new(HomeVec(first), new.export_refused);
        let homes = KBox::pin_init(new_mutex!(homes), GFP_KERNEL)?;
        let mut object = KBox::new(
            Object {
                gem: pin_init::zeroed(),
                place,
                link,
                homes,
                created: None,
                used,
                session_lost: AtomicBool::new(false),
            },
            GFP_KERNEL,
        )?;
        object.created = Some(prepare_home(&object.link, &object.place)?);
        let object = KBox::into_raw(object);
        // SAFETY: the object is new, its size is whole pages, and its device valid. From here on
        // the reference count of the object owns its memory, which `free` releases.
        unsafe {
            (*object).gem.funcs = &raw const FUNCS.0;
            sys::drm_gem_private_object_init(drm, &raw mut (*object).gem, len);
            if let Place::GuestRam(_) = (*object).place {
                (*object).used.fetch_add(new.size, Ordering::Relaxed);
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
        // SAFETY: nothing else refers to the object, so its prepared home is the reference's to
        // take.
        let created = unsafe { self.0.as_mut() }.created.take();
        if let Some(kept) = created {
            let object = SessionObject {
                session,
                object: id,
            };
            let _room_reserved_in_with_place = self.keep(Home { object, kept });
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
        // SAFETY: the lookup took the reference.
        unsafe { ObjectRef::adopt(gem) }
    }

    /// # Safety
    ///
    /// `gem` is a valid object, which the caller keeps from going during the call.
    pub(crate) unsafe fn opened(gem: NonNull<sys::drm_gem_object>) -> Result<ObjectRef, Errno> {
        // SAFETY: the caller vouches for the object, of which the `ObjectRef` owns the reference.
        unsafe {
            sys::drm_gem_object_get(gem.as_ptr());
            ObjectRef::adopt(gem)
        }
    }

    /// # Safety
    ///
    /// `gem` is a valid object, and the caller hands its reference of the object over.
    pub(crate) unsafe fn adopt(gem: NonNull<sys::drm_gem_object>) -> Result<ObjectRef, Errno> {
        // SAFETY: the object is valid. Every object with the functions of the driver is an
        // `Object`. The DRM core refuses a dma-buf of another driver, since the driver imports
        // none, so an object without them is never one of the driver.
        if unsafe { gem.as_ref() }.funcs != &raw const FUNCS.0 {
            // SAFETY: the caller handed the reference over.
            unsafe { sys::drm_gem_object_put(gem.as_ptr()) };
            return Err(Errno::EINVAL);
        }
        Ok(ObjectRef(gem.cast()))
    }

    pub(crate) fn id(&self, session: Option<SessionId>) -> Result<ObjectId, Errno> {
        self.object().homes.lock().id(session)
    }

    pub(crate) fn home_for(&self, session: Option<SessionId>) -> Option<SessionObject> {
        let object = self.object();
        let homes = object.homes.lock();
        homes.home_for(session, &*object.link)
    }

    pub(crate) fn with_homes<T>(&self, f: impl FnOnce(&mut ObjectHomes, &Link) -> T) -> T {
        let object = self.object();
        f(&mut object.homes.lock(), &object.link)
    }

    pub(crate) fn link(&self) -> &Link {
        &self.object().link
    }

    pub(crate) fn link_arc(&self) -> Arc<Link> {
        self.object().link.clone()
    }

    pub(crate) fn prepare_home(&self) -> Result<Kept, Errno> {
        let object = self.object();
        prepare_home(&object.link, &object.place).map_err(errno)
    }

    pub(crate) fn keep(&self, mut home: Home<Kept>) -> Result<(), Errno> {
        let object = self.object();
        if let Some(node) = home.kept.node.take() {
            let registered = Registered::new(RegisteredObject(self.0));
            object
                .link
                .register(node.into_node(home.object, registered));
        }
        let added = object.homes.lock().add(home);
        added.map_err(|(OutOfMemory, home)| {
            object.link.unregister(home.object);
            close(&object.link, home, false);
            Errno::ENOMEM
        })
    }

    pub(crate) fn discard(&self, kept: Kept) {
        discard(&self.object().link, kept);
    }

    fn mmap_offset(&self) -> Result<u64> {
        self.prepare_mmap()?;
        // SAFETY: the offset node of the object was set up above, and remains until the object
        // is released.
        Ok(unsafe { sys::drm_vma_node_offset_addr(&raw mut (*self.gem()).vma_node) })
    }

    pub(crate) fn fact(&self, fact: ObjectFact) -> Result<u64, Errno> {
        match fact {
            ObjectFact::MmapOffset => self.mmap_offset().map_err(errno),
            ObjectFact::Size => u64::try_from(self.object().gem.size).map_err(|_| Errno::EIO),
        }
    }

    pub(crate) fn prepare_mmap(&self) -> Result {
        // SAFETY: the object is valid; the offset remains valid until the object is released.
        kernel::error::to_result(unsafe { sys::drm_gem_create_mmap_offset(self.gem()) })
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

fn prepare_home(link: &Link, place: &Place) -> Result<Kept> {
    let node = RBTreeNodeReservation::new(GFP_KERNEL)?;
    let pages = place.keeper()?;
    let close = link.prepare_close(CLOSE_LEN, CLOSED_LEN)?;
    Ok(Kept {
        close,
        pages,
        node: Some(node),
    })
}

fn discard(link: &Link, kept: Kept) {
    link.cancel_close(kept.close);
}

fn close(link: &Link, home: Home<Kept>, leak_pages: bool) {
    let Home {
        object: SessionObject { session, object },
        kept: Kept { close, pages, .. },
    } = home;
    let held = if leak_pages {
        core::mem::forget(pages);
        None
    } else {
        pages
    };
    let args = close_object(object);
    link.send_close(close, &close_request(session, &args), held);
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

static FUNCS: StaticOps<sys::drm_gem_object_funcs> = StaticOps(sys::drm_gem_object_funcs {
    free: Some(free),
    open: Some(drm::object_opened),
    mmap: Some(mmap),
    vm_ops: &raw const VM_OPS.0,
    ..pin_init::zeroed()
});

static VM_OPS: StaticOps<sys::vm_operations_struct> = StaticOps(sys::vm_operations_struct {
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
    let Ok((resumed, ())) = object.resumed(|_, _| ()) else {
        return SIGBUS;
    };
    let _fault = resumed.begin_fault();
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
    let Some(region) = object.link.region() else {
        return SIGBUS;
    };
    loop {
        let seen = object.link.resumes();
        let mut state = mapping.lock();
        if state.releasing {
            drop(state);
            if object.link.wait_resumed(seen).is_err() {
                return SIGBUS;
            }
            continue;
        }
        if state.mapped.is_none() {
            let releases = state.releases;
            drop(state);
            let Ok((resumed, home)) = object.resumed(|homes, resumed| homes.live(resumed)) else {
                return SIGBUS;
            };
            drop(resumed);
            let Some(home) = home else {
                return SIGBUS;
            };
            let offset = match object.link.map_region(home) {
                Ok(offset) => offset,
                Err(_) if !object.link.live(home.session) => continue,
                Err(_) => return SIGBUS,
            };
            state = mapping.lock();
            if state.releasing || state.releases != releases {
                continue;
            }
            if state.mapped.is_none() {
                let size = u64::try_from(object.gem.size);
                let placed = match size
                    .map_err(|_| ERANGE)
                    .and_then(|size| region.place(offset, size, Caching::WriteCombined))
                {
                    Ok(placed) => placed,
                    Err(error) if error == ENOMEM => return OOM,
                    Err(error) => {
                        pr_err!(
                            "cannot place object {} ({} bytes at {offset:#x}) in the shared \
                             memory region: {error:?}\n",
                            home.object.0.get(),
                            object.gem.size
                        );
                        return SIGBUS;
                    }
                };
                state.mapped = Some(Mapped { home, placed });
            }
        }
        drop(state);
        let Ok((resumed, ())) = object.resumed(|_, _| ()) else {
            return SIGBUS;
        };
        let state = mapping.lock();
        if state.releasing {
            drop(state);
            drop(resumed);
            continue;
        }
        let Some(mapped) = &state.mapped else {
            continue;
        };
        let Some((pfn, left)) = mapped.placed.frames(page) else {
            return SIGBUS;
        };
        drop(state);
        let _fault = resumed.begin_fault();
        // SAFETY: the caller vouches for the mapping, and the frames are the object's in the
        // shared memory region.
        return unsafe { insert(sys::vmf_insert_pfn, vma, address, pfn, left.min(room)) };
    }
}

impl Object {
    fn resumed<T>(
        &self,
        f: impl Fn(&ObjectHomes, &Resumed<'_>) -> T,
    ) -> Result<(Resumed<'_>, T), Errno> {
        loop {
            let seen = self.link.resumes();
            {
                let homes = self.homes.lock();
                if let Some(resumed) = self.link.resumed_now(homes.sessions()) {
                    let found = f(&homes, &resumed);
                    return Ok((resumed, found));
                }
            }
            self.link.wait_resumed(seen)?;
        }
    }
}

impl RegisteredObject {
    /// # Safety
    ///
    /// The object is registered as `home`, as it is until its release removes it from the
    /// registry while the link is locked, which the caller has locked.
    pub(crate) unsafe fn begin_release(&self, home: SessionObject) -> Option<Placed> {
        // SAFETY: the object is valid while it is registered.
        let object = unsafe { self.0.as_ref() };
        if let Place::Host(mapping) = &object.place {
            let mut state = mapping.lock();
            state.releases = state.releases.wrapping_add(1);
            state.releasing = true;
            if state
                .mapped
                .as_ref()
                .is_some_and(|mapped| mapped.home == home)
            {
                return state.mapped.take().map(|mapped| mapped.placed);
            }
        }
        None
    }

    /// # Safety
    ///
    /// As for [`RegisteredObject::begin_release`].
    pub(crate) unsafe fn end_release(&self) {
        // SAFETY: the object is valid while it is registered.
        let object = unsafe { self.0.as_ref() };
        if let Place::Host(mapping) = &object.place {
            mapping.lock().releasing = false;
        }
    }

    /// # Safety
    ///
    /// As for [`RegisteredObject::begin_release`].
    pub(crate) unsafe fn detach(&self, home: SessionObject) -> Option<Placed> {
        // SAFETY: the object is valid while it is registered.
        let object = unsafe { self.0.as_ref() };
        if let Place::Host(mapping) = &object.place {
            let mut state = mapping.lock();
            state.releases = state.releases.wrapping_add(1);
            if state
                .mapped
                .as_ref()
                .is_some_and(|mapped| mapped.home == home)
            {
                return state.mapped.take().map(|mapped| mapped.placed);
            }
        }
        None
    }

    /// # Safety
    ///
    /// As for [`RegisteredObject::begin_release`].
    pub(crate) unsafe fn mark_lost(&self) {
        // SAFETY: the object is valid while it is registered.
        unsafe { self.0.as_ref().session_lost.store(true, Ordering::Release) };
    }

    /// # Safety
    ///
    /// As for [`RegisteredObject::begin_release`].
    pub(crate) unsafe fn zap(&self) {
        // SAFETY: the object is valid while it is registered, and so is its device.
        unsafe { sys::ftlproxy_gem_unmap_user((&raw const self.0.as_ref().gem).cast_mut()) };
    }
}

unsafe extern "C" fn free(gem: *mut sys::drm_gem_object) {
    let object = gem.cast::<Object>();
    // SAFETY: the object is an `Object` from `ObjectRef::with_place`, and this is its release. It
    // leaves the registry of its link under each of its homes and the objects of memory of the
    // caller of its file first. Its parts are read out once each, the emptied lock of its homes is
    // freed, and its memory is freed without them.
    let (size, place, link, homes, share, created, used, session_lost) = unsafe {
        let empty = Homes::new(HomeVec(KVec::new()), None);
        let (homes, share) = core::mem::replace(&mut *(*object).homes.lock(), empty).into_parts();
        for home in homes.iter() {
            (*object).link.unregister(home.object);
        }
        if let Place::CallerPages(pages) = &(*object).place {
            if let Some(objects) = &pages.objects {
                let start = pages.pages.memory().addr();
                objects.forget(start, NonNull::new_unchecked(object));
            }
        }
        sys::drm_gem_object_release(gem);
        let Object {
            gem: released,
            place,
            link,
            homes: emptied,
            created,
            used,
            session_lost,
        } = &*object;
        let session_lost = session_lost.load(Ordering::Acquire);
        drop(ptr::read(emptied));
        let parts = (
            released.size,
            ptr::read(place),
            ptr::read(link),
            homes,
            share,
            ptr::read(created),
            ptr::read(used),
            session_lost,
        );
        drop(KBox::<MaybeUninit<Object>>::from_raw(object.cast()));
        parts
    };
    if let Place::GuestRam(_) = place {
        used.fetch_sub(size as u64, Ordering::Relaxed);
    }
    drop(place);
    if let Some(kept) = created {
        discard(&link, kept);
    }
    for home in homes.0 {
        close(&link, home, session_lost);
    }
    if let Some(share) = share {
        let release = Request::ReleaseShare {
            exporter: share.exporter,
            share: share.id,
        };
        link.send_close(share.release, &release, None);
    }
}
