// SPDX-License-Identifier: GPL-2.0-only

use core::num::NonZeroU64;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

use ftlproxy_core::driver::{Driver as _, DriverState};
use ftlproxy_core::rewrite::ClockId;
use ftlproxy_core::walk::{
    ArgumentSize, CallerMemory, Completion, DeviceFact, FactObject, MemoryObject, ObjectFact,
    Queue, Registry as _,
};
use ftlproxy_guest::session::FileSession;
use ftlproxy_guest::share;
use ftlproxy_guest::wait::{Slept, Target, WatchState};
use ftlproxy_guest::{
    enter_file_vm, Backend, CallerObject, Facts, Fault, NewObject, Submitted, UserMemory, Vm,
    VmMap, Wait, Waits,
};
use ftlproxy_vendors::Vendor;
use ftlproxy_vm::{Bindings, List, Mapping};
use ftlproxy_wire::session::{Fence, ObjectId, QueueId, QueueWatch, SessionVm, Watch, WatchId};
use ftlproxy_wire::{
    pages, Buffer, Errno, OutOfMemory, Reply, Request, SessionFile, SessionId, SessionObject,
};
use kernel::alloc::KVVec;
use kernel::bindings;
use kernel::page::PAGE_SIZE;
use kernel::prelude::*;
use kernel::rbtree::{RBTree, RBTreeNodeReservation};
use kernel::sync::{Arc, CondVar, CondVarTimeoutResult, Mutex};
use kernel::uaccess::{UserPtr, UserSlice};
use kernel::{new_condvar, new_mutex};

use crate::character::{self, CharacterDevices};
use crate::drm::{self, DrmFile, Registration};
use crate::errno::{errno, error};
use crate::fence::{classify, FenceRef, ProxyRoom};
use crate::gem::{CallerObjects, NewCallerObject, ObjectRef};
use crate::link::{Bytes, Link, QueueRoom, ReplyFrame, Unanswered};
use crate::pci_driver::Probe;
use crate::share::ObjectSharing;
use crate::sys;
use crate::user_pages::UserPages;

pub(crate) struct Presented {
    pub(crate) version: drm::Version,
    pub(crate) vendor: Vendor,
    pub(crate) character_minors: KVec<u32>,
    pub(crate) link: Arc<Link>,
}

/// The DRM device and the character devices of a presented GPU, which go in this order.
pub(crate) struct PresentedDevices {
    _drm: Registration,
    _characters: CharacterDevices,
}

impl Probe for Presented {
    type Bound = PresentedDevices;

    unsafe fn probe(&self, dev: *mut sys::device) -> Result<PresentedDevices> {
        let (ram, used) = (ram()?, Arc::new(AtomicU64::new(0), GFP_KERNEL)?);
        // SAFETY: the caller passes a valid device, which the function keeps while it is bound.
        let characters = unsafe {
            CharacterDevices::register(
                dev,
                self.vendor,
                &self.character_minors,
                &self.link,
                ram,
                &used,
            )
        }?;
        let forwarder = Forwarder {
            vendor: self.vendor,
            link: self.link.clone(),
            ram,
            used,
        };
        // SAFETY: the caller passes a valid device.
        let drm =
            unsafe { Registration::new(dev, &self.version, forwarder, self.vendor.commands()) }?;
        Ok(PresentedDevices {
            _drm: drm,
            _characters: characters,
        })
    }
}

struct Forwarder {
    vendor: Vendor,
    link: Arc<Link>,
    ram: u64,
    used: Arc<AtomicU64>,
}

/// # Safety
///
/// `file` is a valid open DRM file whose `file_operations` match `ftlproxy_gem_fops`.
pub(crate) unsafe fn link_of_drm_file(file: *mut sys::drm_file) -> Option<Arc<Link>> {
    // SAFETY: the caller vouches for `file`, and the link is cloned before returning.
    unsafe { drm::files_of::<Forwarder>(file) }.map(|forwarder| forwarder.link.clone())
}

#[pin_data]
struct File {
    #[pin]
    session: Mutex<FileSession>,
    #[pin]
    vms: Mutex<Vms>,
    memory: Arc<CallerObjects>,
    #[pin]
    driver_state: Mutex<DriverState>,
    #[pin]
    changing: Mutex<bool>,
    #[pin]
    changed: CondVar,
}

impl drm::Files for Forwarder {
    type File = File;

    fn open(&self) -> impl PinInit<File, Error> {
        try_pin_init!(File {
            session <- new_mutex!(FileSession::Unopened),
            vms <- new_mutex!(self.file_vms()?),
            memory: CallerObjects::new()?,
            driver_state <- new_mutex!(DriverState::default()),
            changing <- new_mutex!(false),
            changed <- new_condvar!(),
        }? Error)
    }

    fn is_caller_sized(&self, nr: u32) -> bool {
        self.vendor.argument_size(nr) == Some(ArgumentSize::CallerSized)
    }

    fn ioctl(&self, file: &File, drm_file: DrmFile<'_>, nr: u32, args: &mut [u8]) -> Result {
        let mut calls = self.calls(file);
        let mut names = Names {
            forwarder: self,
            file,
            drm_file,
            held: KVec::new(),
            new: None,
            mapped: KVec::new(),
            signals: KVec::new(),
            proxy: None,
            queue: None,
            serial: None,
        };
        let mut guest = Guest {
            ram: self.ram,
            used: &self.used,
        };
        ftlproxy_guest::forward::<_, _, _, _, Bytes>(
            &self.vendor,
            &mut calls,
            &mut names,
            &mut Caller,
            &mut guest,
            nr,
            args,
        )
        .map_err(error)
    }

    fn exporting(&self, file: &File, drm_file: DrmFile<'_>, handle: u32) -> Result {
        // SAFETY: the file is open while the export from it runs.
        let object = unsafe { ObjectRef::lookup(drm_file.file(), handle) }.map_err(error)?;
        object.prepare_mmap()?;
        let from = file.session.lock().current().ok().flatten();
        let mut sharing = ObjectSharing::new(self.calls(file), &object);
        let _share_that_imports_find_on_the_object =
            share::export(&mut sharing, from).map_err(error)?;
        Ok(())
    }

    fn object_opened(
        &self,
        file: &File,
        _drm_file: DrmFile<'_>,
        object: NonNull<sys::drm_gem_object>,
    ) -> Result {
        // SAFETY: the DRM core opens a valid object, which the handle that it makes keeps.
        let object = unsafe { ObjectRef::opened(object) }.map_err(error)?;
        let mut sharing = ObjectSharing::new(self.calls(file), &object);
        share::import(&mut sharing).map_err(error)
    }

    fn close(&self, file: &File) {
        if let Some(session) = file.session.lock().close() {
            self.link.close_session(session);
        }
    }
}

impl Forwarder {
    fn file_vms(&self) -> Result<Vms, Error> {
        let mut vms = Vms {
            tree: RBTree::new(),
            room: None,
        };
        enter_file_vm(&self.vendor, &mut vms).map_err(|OutOfMemory| ENOMEM)?;
        Ok(vms)
    }

    fn calls<'a>(&'a self, file: &'a File) -> Calls<'a> {
        Calls {
            link: &self.link,
            file: SessionFile::Render,
            session: &file.session,
            memory: Some(&*file.memory),
            frame: None,
        }
    }
}

/// The calls of one guest file on the host file `file`, in the session `session`, with the objects
/// of memory of the caller `memory` of a file that has them.
pub(crate) struct Calls<'a> {
    pub(crate) link: &'a Link,
    pub(crate) file: SessionFile,
    pub(crate) session: &'a Mutex<FileSession>,
    pub(crate) memory: Option<&'a CallerObjects>,
    pub(crate) frame: Option<ReplyFrame>,
}

/// The session of a guest file with the session state `session` on the host file `file`, which
/// opens over `link` for a file without one yet.
///
/// # Errors
///
/// Fails with the error of opening the session, or with `ECANCELED` for a session that ended or
/// that the host lost.
pub(crate) fn session_of(
    link: &Link,
    file: SessionFile,
    session: &Mutex<FileSession>,
) -> Result<SessionId, Errno> {
    let current = session.lock().current()?;
    let id = match current {
        Some(id) => id,
        None => {
            let opened = link.open_session(file).map_err(errno)?;
            let opened = session.lock().opened(opened);
            if let Some(unused) = opened.close {
                link.close_session(unused);
            }
            opened.session
        }
    };
    link.check(id).map_err(errno)?;
    Ok(id)
}

impl Backend for Calls<'_> {
    fn session(&mut self) -> Result<SessionId, Errno> {
        session_of(self.link, self.file, self.session)
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        reply_len: usize,
        wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        let frame = match self.link.call(request, reply_len, wait) {
            Ok(frame) => frame,
            Err(Unanswered::Abandoned(cause)) if wait == Wait::Killable => {
                if let Some(session) = self.session.lock().end() {
                    self.link.close_session(session);
                }
                return Err(errno(cause));
            }
            Err(unanswered) => return Err(errno(unanswered.error())),
        };
        self.frame.insert(frame).reply()
    }

    fn wake(&mut self) {
        self.link.wake();
    }
}

impl Waits for Calls<'_> {
    fn opened(&mut self) -> Result<Option<SessionId>, Errno> {
        self.session.lock().current()
    }

    fn woken(&mut self) -> u64 {
        self.link.woken()
    }

    fn sleep(&mut self, seen: u64, ticks: u64) -> Slept {
        let jiffies = usize::try_from(ticks).unwrap_or(usize::MAX);
        match self.link.wait_events(seen, jiffies) {
            CondVarTimeoutResult::Woken { jiffies } => Slept::Woken {
                left: u64::try_from(jiffies).unwrap_or(u64::MAX),
            },
            CondVarTimeoutResult::Timeout => Slept::TimedOut,
            CondVarTimeoutResult::Signal { .. } => Slept::Interrupted(errno(ERESTARTSYS)),
        }
    }

    fn ticks(&mut self, timeout: i64, absolute: bool) -> u64 {
        // SAFETY: the conversions have no precondition.
        let jiffies = unsafe {
            if absolute {
                sys::drm_timeout_abs_to_jiffies(timeout).unsigned_abs()
            } else {
                sys::nsecs_to_jiffies(timeout.unsigned_abs())
            }
        };
        u64::try_from(jiffies).unwrap_or(u64::MAX)
    }

    fn mapped(&mut self, addr: u64) -> Option<(SessionObject, u64)> {
        let mapped = ObjectRef::mapped(addr);
        let in_memory = || self.memory.and_then(|memory| memory.value_at(addr));
        let (object, offset) = mapped.or_else(in_memory)?;
        let session = self.session.lock().current().ok().flatten();
        Some((object.home_for(session)?, offset))
    }

    fn watch(&mut self, target: Target) -> Result<WatchId, Errno> {
        let session = target.session();
        let request = |watch| match target {
            Target::Value {
                object,
                offset,
                condition,
                queue,
            } => Request::Watch {
                session,
                watch: Watch {
                    watch,
                    object: object.object,
                    offset,
                    value: condition.value,
                    mask: condition.mask,
                    compare: condition.compare,
                    queue,
                },
            },
            Target::Queue { queue, .. } => Request::WatchQueue {
                session,
                watch: QueueWatch { watch, queue },
            },
        };
        self.link.watch(session, request, Wait::Interruptible)
    }

    fn state(&mut self, session: SessionId, watch: WatchId) -> Option<WatchState> {
        self.link.watch_state(session, watch)
    }

    fn cancel(&mut self, session: SessionId, watch: WatchId) {
        self.link.cancel_watch(session, watch);
    }
}

struct Names<'a> {
    forwarder: &'a Forwarder,
    file: &'a File,
    drm_file: DrmFile<'a>,
    held: KVec<ObjectRef>,
    new: Option<ObjectRef>,
    mapped: KVec<(CallerMemory, MemoryObject)>,
    signals: KVec<Signal>,
    proxy: Option<ProxyRoom>,
    queue: Option<QueueRoom>,
    serial: Option<Serial<'a>>,
}

impl Names<'_> {
    fn session(&self) -> Option<SessionId> {
        self.file.session.lock().current().ok().flatten()
    }

    fn record_mapped(
        &mut self,
        memory: CallerMemory,
        mapped: MemoryObject,
        object: ObjectRef,
    ) -> Result<(), Errno> {
        self.mapped
            .push((memory, mapped), GFP_KERNEL)
            .map_err(|_| Errno::ENOMEM)?;
        self.held
            .push(object, GFP_KERNEL)
            .map_err(|_| Errno::ENOMEM)
    }

    fn syncobj_fence(&self, handle: u32, point: Option<u64>) -> Result<FenceRef, Errno> {
        let mut found = core::ptr::null_mut();
        // SAFETY: the file is open while the ioctl on it runs. A fence that the lookup finds has a
        // reference, which the `FenceRef` drops.
        unsafe {
            let looked_up = sys::drm_syncobj_find_fence(
                self.drm_file.file(),
                handle,
                point.unwrap_or(0),
                0,
                &mut found,
            );
            kernel::error::to_result(looked_up).map_err(errno)?;
            FenceRef::adopt(found).ok_or(Errno::EINVAL)
        }
    }
}

struct Serial<'a>(&'a File);

impl Drop for Serial<'_> {
    fn drop(&mut self) {
        *self.0.changing.lock() = false;
        self.0.changed.notify_one();
    }
}

impl ftlproxy_guest::File for Names<'_> {
    type Vms = Vms;
    type Pinned = NewCallerObject;

    fn vms<R>(&mut self, f: impl FnOnce(&mut Vms) -> R) -> R {
        f(&mut self.file.vms.lock())
    }

    fn serialize(&mut self) -> Result<(), Errno> {
        if self.serial.is_some() {
            return Ok(());
        }
        let mut changing = self.file.changing.lock();
        while *changing {
            if self.file.changed.wait_interruptible(&mut changing) {
                return Err(errno(ERESTARTSYS));
            }
        }
        *changing = true;
        self.serial = Some(Serial(self.file));
        Ok(())
    }

    fn object(&mut self, handle: u32) -> Result<ObjectId, Errno> {
        // SAFETY: the file is open while the ioctl on it runs.
        let object = unsafe { ObjectRef::lookup(self.drm_file.file(), handle) }?;
        let id = object.id(self.session())?;
        self.held
            .push(object, GFP_KERNEL)
            .map_err(|_| Errno::ENOMEM)?;
        Ok(id)
    }

    fn held(&mut self, id: ObjectId) -> Option<ObjectRef> {
        let session = self.session();
        let mut held = self.held.iter();
        held.find(|object| object.id(session) == Ok(id)).cloned()
    }

    fn allocate<B: Buffer>(&mut self, new: NewObject, list: &mut B) -> Result<(), Errno> {
        let forwarder = self.forwarder;
        // SAFETY: the device of the file is valid while the ioctl on the file runs.
        let object = unsafe {
            ObjectRef::new(
                self.drm_file.drm(),
                new,
                forwarder.link.clone(),
                forwarder.used.clone(),
            )
        }
        .map_err(errno)?;
        if let Some(runs) = object.runs() {
            pages::push(list, &runs.map_err(errno)?).map_err(|_| Errno::ENOMEM)?;
        }
        self.new = Some(object);
        Ok(())
    }

    fn created(&mut self, id: ObjectId) {
        let session = self.session();
        if let (Some(object), Some(session)) = (self.new.as_mut(), session) {
            // SAFETY: the object is the ioctl's alone.
            unsafe { object.created(session, id) };
        }
    }

    fn caller_memory<B: Buffer>(
        &mut self,
        memory: CallerMemory,
        list: &mut B,
    ) -> Result<CallerObject<NewCallerObject>, Errno> {
        let session = self.session();
        let sharing = self.file.memory.sharing(memory, session).map_err(errno)?;
        match sharing {
            Some((object, shared)) if shared.whole => {
                let mapped = MemoryObject {
                    object: object.id(session)?.0,
                    offset: shared.offset,
                };
                self.record_mapped(memory, mapped, object)?;
                return Ok(CallerObject::Mapped(mapped));
            }
            Some(_) if memory.writable() => return Err(Errno::EINVAL),
            Some(_) | None => {}
        }
        let pages = UserPages::pin(memory).map_err(errno)?;
        pages::push(list, &pages.runs().map_err(errno)?).map_err(|_| Errno::ENOMEM)?;
        let forwarder = self.forwarder;
        // SAFETY: the device of the file is valid while the ioctl on the file runs.
        let object = unsafe {
            NewCallerObject::new(
                self.drm_file.drm(),
                pages,
                &self.file.memory,
                forwarder.link.clone(),
                forwarder.used.clone(),
            )
        };
        object.map(CallerObject::Pinned).map_err(errno)
    }

    fn memory_created(
        &mut self,
        pinned: NewCallerObject,
        session: SessionId,
        id: ObjectId,
    ) -> Result<(), Errno> {
        let (memory, object) = pinned.created(session, id);
        let mapped = MemoryObject {
            object: id.0,
            offset: 0,
        };
        self.record_mapped(memory, mapped, object)
    }

    fn caller_object(&mut self, memory: CallerMemory) -> Option<MemoryObject> {
        let mut mapped = self.mapped.iter().rev();
        mapped
            .find(|(of, _)| *of == memory)
            .map(|(_, object)| *object)
    }

    fn driver_state(&mut self) -> DriverState {
        *self.file.driver_state.lock()
    }

    fn set_driver_state(&mut self, state: DriverState) {
        *self.file.driver_state.lock() = state;
    }

    fn handle(&mut self) -> Result<u32, Errno> {
        let object = self.new.take().ok_or(Errno::EIO)?;
        // SAFETY: the file is open while the ioctl on it runs. Dropping the reference of the ioctl
        // leaves the handle the only one.
        unsafe { object.handle(self.drm_file.file()) }.map_err(errno)
    }

    fn object_fact(&mut self, object: FactObject, fact: ObjectFact) -> Result<u64, Errno> {
        match object {
            FactObject::New => self.new.as_ref().ok_or(Errno::EIO)?.fact(fact),
            FactObject::Handle(handle) => {
                // SAFETY: the file is open while the ioctl on it runs.
                unsafe { ObjectRef::lookup(self.drm_file.file(), handle) }?.fact(fact)
            }
        }
    }

    fn device_fact(&mut self, fact: DeviceFact) -> Result<u32, Errno> {
        match fact {
            DeviceFact::PrimaryIndex => {
                // SAFETY: the device is valid while an ioctl on it runs, and a DRM device that is no
                // accelerator has its primary minor from its initialization on (`drm_dev_init` in
                // `drivers/gpu/drm/drm_drv.c` of Linux 7.3.5, checked on 2026-12-18).
                let index = unsafe { (*(*self.drm_file.drm()).primary).index };
                u32::try_from(index).map_err(|_| Errno::EIO)
            }
        }
    }

    fn character_file(&mut self, fd: u32) -> Result<Option<SessionId>, Errno> {
        character::session_of_descriptor(&self.forwarder.link, fd)
    }

    fn queue(&mut self, queue: QueueId) -> Result<Queue, Errno> {
        let session = self.session().ok_or(Errno::ENOENT)?;
        let found = self.forwarder.link.queue(session, queue);
        found.ok_or(Errno::ENOENT)
    }

    fn queue_banned(&mut self, queue: QueueId) -> Result<bool, Errno> {
        let session = self.file.session.lock().current()?.ok_or(Errno::ENOENT)?;
        self.forwarder.link.queue_banned(session, queue)
    }

    fn ban_queue(&mut self, queue: QueueId) {
        if let Some(session) = self.session() {
            self.forwarder.link.ban_queue(session, queue);
        }
    }

    fn reserve_queue(&mut self) -> Result<(), Errno> {
        if self.queue.is_none() {
            let room = RBTreeNodeReservation::new(GFP_KERNEL).map_err(|_| Errno::ENOMEM)?;
            self.queue = Some(room);
        }
        Ok(())
    }

    fn add_queue(&mut self, id: QueueId, queue: Queue) -> Result<(), Errno> {
        let (room, session) = self.queue.take().zip(self.session()).ok_or(Errno::EIO)?;
        self.forwarder.link.add_queue(session, id, queue, room)
    }

    fn add_bind_queue(&mut self, id: QueueId) -> Result<(), Errno> {
        let (room, session) = self.queue.take().zip(self.session()).ok_or(Errno::EIO)?;
        self.forwarder.link.add_bind_queue(session, id, room)
    }

    fn idle(&mut self, queue: QueueId) -> Result<(), Errno> {
        match self.session() {
            Some(session) => self.forwarder.link.wait_idle(session, queue),
            None => Ok(()),
        }
    }

    fn wait_fence(&mut self, fence: Fence) -> Result<(), Errno> {
        match self.session() {
            Some(session) => self.forwarder.link.wait_point(session, fence),
            None => Ok(()),
        }
    }

    fn remove_queue(&mut self, queue: QueueId) {
        if let Some(session) = self.session() {
            self.forwarder.link.remove_queue(session, queue);
        }
    }

    fn host_fence(&mut self, handle: u32, point: Option<u64>) -> Result<Option<Fence>, Errno> {
        let fence = self.syncobj_fence(handle, point)?;
        let link_id = self.forwarder.link.id();
        Ok(self
            .session()
            .and_then(|session| classify(&fence, link_id, session)))
    }

    fn wait(&mut self, handle: u32, point: Option<u64>) -> Result<(), Errno> {
        let fence = self.syncobj_fence(handle, point)?;
        // SAFETY: the fence is valid while the reference exists. MAX_SCHEDULE_TIMEOUT: no timeout.
        let waited = unsafe { sys::dma_fence_wait_timeout(fence.as_ptr(), true, c_long::MAX) };
        match c_int::try_from(waited) {
            Ok(waited) if waited < 0 => Err(errno(Error::from_errno(waited))),
            _ => Ok(()),
        }
    }

    fn signal(&mut self, handle: u32, point: Option<u64>) -> Result<(), Errno> {
        // SAFETY: the file is open while the ioctl on it runs; the lookup takes a reference.
        let syncobj = unsafe { sys::drm_syncobj_find(self.drm_file.file(), handle) };
        let syncobj = NonNull::new(syncobj).ok_or(Errno::ENOENT)?;
        let mut signal = Signal {
            syncobj,
            chain: None,
            point: point.unwrap_or(0),
        };
        if point.is_some() {
            // SAFETY: the shim has no precondition.
            let chain = unsafe { sys::ftlproxy_dma_fence_chain_alloc() };
            signal.chain = Some(NonNull::new(chain).ok_or(Errno::ENOMEM)?);
        }
        self.signals
            .push(signal, GFP_KERNEL)
            .map_err(|_| Errno::ENOMEM)
    }

    fn reserve_proxy(&mut self) -> Result<(), Errno> {
        if self.proxy.is_none() {
            self.proxy = Some(ProxyRoom::new()?);
        }
        Ok(())
    }

    fn signal_all(&mut self, submitted: Submitted) -> Result<(), Errno> {
        let fence = match submitted {
            Submitted::Done => FenceRef::stub(),
            Submitted::Running { session, fence } => {
                let room = self.proxy.take();
                let proxy = self.forwarder.link.submitted(session, fence, room);
                match proxy {
                    Some(proxy) => proxy,
                    None if self.signals.is_empty() => return Ok(()),
                    None => return Err(Errno::EIO),
                }
            }
        };
        for signal in self.signals.drain_all() {
            signal.send(&fence);
        }
        Ok(())
    }
}

struct Signal {
    syncobj: NonNull<sys::drm_syncobj>,
    chain: Option<NonNull<sys::dma_fence_chain>>,
    point: u64,
}

impl Signal {
    fn send(mut self, fence: &FenceRef) {
        // SAFETY: the syncobj has the reference of the signal, and the fence is valid, of which
        // installing takes a reference of its own. The node of the timeline goes to the syncobj.
        unsafe {
            match self.chain.take() {
                Some(chain) => sys::drm_syncobj_add_point(
                    self.syncobj.as_ptr(),
                    chain.as_ptr(),
                    fence.as_ptr(),
                    self.point,
                ),
                None => sys::drm_syncobj_replace_fence(self.syncobj.as_ptr(), fence.as_ptr()),
            }
        }
    }
}

impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: the signal has a reference of the syncobj, and a node that no timeline took.
        unsafe {
            if let Some(chain) = self.chain {
                sys::ftlproxy_dma_fence_chain_free(chain.as_ptr());
            }
            sys::ftlproxy_syncobj_put(self.syncobj.as_ptr());
        }
    }
}

struct Vms {
    tree: RBTree<SessionVm, Vm<Mappings>>,
    room: Option<RBTreeNodeReservation<SessionVm, Vm<Mappings>>>,
}

impl VmMap for Vms {
    type Mappings = Mappings;

    fn get(&mut self, vm: SessionVm) -> Option<&mut Vm<Mappings>> {
        self.tree.get_mut(&vm)
    }

    fn reserve(&mut self) -> Result<(), OutOfMemory> {
        if self.room.is_none() {
            let room = RBTreeNodeReservation::new(GFP_KERNEL).map_err(|_| OutOfMemory)?;
            self.room = Some(room);
        }
        Ok(())
    }

    fn insert(&mut self, vm: SessionVm, completion: Completion) -> Result<(), OutOfMemory> {
        let room = self.room.take().ok_or(OutOfMemory)?;
        let bindings = Bindings::new(Mappings(KVVec::new()));
        self.tree.insert(room.into_node(
            vm,
            Vm {
                completion,
                bind_queue: None,
                bindings,
            },
        ));
        Ok(())
    }

    fn remove(&mut self, vm: SessionVm) {
        self.tree.remove(&vm);
    }
}

struct Mappings(KVVec<Mapping<ObjectRef>>);

impl List for Mappings {
    type Object = ObjectRef;

    fn mappings(&self) -> &[Mapping<ObjectRef>] {
        &self.0
    }

    fn reserve(&mut self, additional: usize) -> Result<(), OutOfMemory> {
        self.0
            .reserve(additional, GFP_KERNEL)
            .map_err(|_| OutOfMemory)
    }

    fn insert(&mut self, index: usize, mapping: Mapping<ObjectRef>) -> Result<(), OutOfMemory> {
        self.0
            .insert_within_capacity(index, mapping)
            .map_err(|_| OutOfMemory)
    }

    fn retain(&mut self, mut keep: impl FnMut(&Mapping<ObjectRef>) -> bool) {
        self.0.retain(|mapping| keep(mapping));
    }
}

pub(crate) struct Caller;

impl UserMemory for Caller {
    fn read(&mut self, addr: u64, bytes: &mut [u8]) -> Result<(), Fault> {
        user(addr, bytes.len())?
            .reader()
            .read_slice(bytes)
            .map_err(|_| Fault)
    }

    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), Fault> {
        user(addr, bytes.len())?
            .writer()
            .write_slice(bytes)
            .map_err(|_| Fault)
    }

    fn accessible(&self, addr: u64, len: usize) -> Result<(), Fault> {
        let addr = usize::try_from(addr).map_err(|_| Fault)?;
        // SAFETY: the shim has no precondition.
        let ok = unsafe { sys::ftlproxy_access_ok(addr, len) };
        ok.then_some(()).ok_or(Fault)
    }
}

fn user(addr: u64, len: usize) -> Result<UserSlice, Fault> {
    let addr = usize::try_from(addr).map_err(|_| Fault)?;
    Ok(UserSlice::new(UserPtr::from_addr(addr), len))
}

pub(crate) struct Guest<'a> {
    pub(crate) ram: u64,
    pub(crate) used: &'a AtomicU64,
}

impl Facts for Guest<'_> {
    fn page_size(&self) -> NonZeroU64 {
        const PAGE: NonZeroU64 = match NonZeroU64::new(PAGE_SIZE as u64) {
            Some(page) => page,
            None => panic!("a page of the guest kernel has bytes"),
        };
        PAGE
    }

    fn ram(&self) -> u64 {
        self.ram
    }

    fn ram_used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    fn clock(&mut self, clock: ClockId) -> Result<u64, Errno> {
        // SAFETY: the clocks can be read in any context but NMI.
        let ns = unsafe {
            match clock {
                ClockId::Monotonic => bindings::ktime_get(),
                ClockId::MonotonicRaw => bindings::ktime_get_raw(),
                ClockId::Realtime => bindings::ktime_get_real(),
                ClockId::Boottime => bindings::ktime_get_boottime(),
                ClockId::Tai => bindings::ktime_get_clocktai(),
            }
        };
        u64::try_from(ns).map_err(|_| Errno::EINVAL)
    }
}

fn ram() -> Result<u64> {
    let mut info = bindings::sysinfo::default();
    // SAFETY: `si_meminfo` fills the struct it is passed.
    unsafe { bindings::si_meminfo(&mut info) };
    u64::try_from(info.totalram)
        .ok()
        .and_then(|pages| pages.checked_mul(u64::from(info.mem_unit)))
        .ok_or(EOVERFLOW)
}
