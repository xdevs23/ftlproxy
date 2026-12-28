// SPDX-License-Identifier: GPL-3.0-only

use core::ops::Deref;
use std::cell::{RefCell, RefMut};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::{Rc, Weak};

use ftlproxy_core::driver::DriverState;
use ftlproxy_core::walk::{
    CallerMemory, DeviceFact, FactObject, MemoryObject, ObjectFact, Queue, Residence,
};
use ftlproxy_guest::share::{Home, HomeList, Homes};
use ftlproxy_guest::{CallerObject, File, NewObject, Submitted, VmMap, shared};
use ftlproxy_wire::pages::{self, PageRun};
use ftlproxy_wire::session::{Fence, ObjectId, QueueId, SessionVm};
use ftlproxy_wire::{Buffer, Errno, OutOfMemory, SessionId, SessionObject};

use super::CREATOR;
use crate::tests::Vms;

#[derive(Debug)]
pub(super) struct TestObject {
    homes: RefCell<Homes<HomeVec, ()>>,
    pages: Option<Rc<CallerMemory>>,
}

pub(super) type Ref = Rc<TestObject>;

impl TestObject {
    fn new(
        home: SessionObject,
        export_refused: Option<Errno>,
        pages: Option<Rc<CallerMemory>>,
    ) -> Ref {
        let mut homes = Homes::new(HomeVec(Vec::new()), export_refused);
        homes
            .add(Home {
                object: home,
                kept: (),
            })
            .unwrap();
        Rc::new(TestObject {
            homes: RefCell::new(homes),
            pages,
        })
    }

    pub(super) fn id(&self, session: SessionId) -> Result<ObjectId, Errno> {
        self.homes.borrow().id(Some(session))
    }

    pub(super) fn homes(&self) -> RefMut<'_, Homes<HomeVec, ()>> {
        self.homes.borrow_mut()
    }
}

impl PartialEq for TestObject {
    fn eq(&self, other: &TestObject) -> bool {
        core::ptr::eq(self, other)
    }
}

#[derive(Debug)]
pub(super) struct HomeVec(Vec<Home<()>>);

impl Deref for HomeVec {
    type Target = [Home<()>];

    fn deref(&self) -> &[Home<()>] {
        &self.0
    }
}

impl HomeList for HomeVec {
    type Kept = ();

    fn push(&mut self, home: Home<()>) -> Result<(), (OutOfMemory, Home<()>)> {
        self.0.push(home);
        Ok(())
    }
}

/// The session of a guest file, which the file that a setup starts with has.
#[derive(Clone, Copy, Debug)]
pub(super) struct Session(pub(super) SessionId);

impl Default for Session {
    fn default() -> Session {
        Session(CREATOR)
    }
}

#[derive(Default)]
pub(super) struct GuestFile {
    pub(super) session: Session,
    pub(super) vms: Vms<Ref>,
    pub(super) handles: BTreeMap<u32, (Ref, u64)>,
    held: Vec<Ref>,
    allocated: Option<(NewObject, Option<ObjectId>)>,
    pub(super) pins: Vec<Weak<CallerMemory>>,
    pub(super) pin_failure: Option<Errno>,
    of_memory: Vec<Weak<TestObject>>,
    mapped: Vec<(CallerMemory, MemoryObject)>,
    pub(super) state: DriverState,
    pub(super) serialized: usize,
    serial: bool,
    pub(super) bind_queue_recorded_while_serializing: Option<(SessionVm, QueueId)>,
    prepared: Vec<(u32, Option<u64>)>,
    pub(super) proxy: bool,
    pub(super) signalled: Vec<(u32, Option<u64>)>,
    pub(super) signalled_with: Option<Submitted>,
    pub(super) waited: Vec<(u32, Option<u64>)>,
    pub(super) pending: BTreeMap<u32, Fence>,
    pub(super) queues: BTreeMap<QueueId, Queue>,
    pub(super) bind_queues: BTreeSet<QueueId>,
    pub(super) bind_queue_failure: Option<Errno>,
    pub(super) banned_queues: BTreeSet<QueueId>,
    room: bool,
    pub(super) idled: Vec<QueueId>,
    pub(super) waited_fences: Vec<Fence>,
    pub(super) wait_fence_error: Option<Errno>,
    pub(super) removed: Vec<QueueId>,
    pub(super) fact_failure: Option<Errno>,
    pub(super) handle_failure: Option<Errno>,
    pub(super) character_files: BTreeMap<u32, SessionId>,
}

pub(super) const PAGES: u64 = 0x4000_0000;

pub(super) fn mmap_offset(handle: u32) -> u64 {
    u64::from(handle) << 20
}

pub(super) fn user_pages(count: u64) -> Vec<PageRun> {
    (0..count)
        .map(|page| PageRun {
            addr: 0x8000_0000 + page * 0x2000,
            len: 0x1000,
        })
        .collect()
}

impl GuestFile {
    pub(super) fn of(session: SessionId) -> GuestFile {
        GuestFile {
            session: Session(session),
            ..GuestFile::default()
        }
    }

    pub(super) fn insert(&mut self, object: Ref, size: u64) -> u32 {
        let handle = self.next_handle();
        let replaced = self.handles.insert(handle, (object, size));
        assert!(replaced.is_none(), "handle {handle} is new");
        handle
    }

    fn next_handle(&self) -> u32 {
        u32::try_from(self.handles.len()).unwrap() + 1
    }

    pub(super) fn pinned(&self) -> Vec<CallerMemory> {
        self.pins
            .iter()
            .filter_map(Weak::upgrade)
            .map(|pins| *pins)
            .collect()
    }

    /// The id that the backend gave the object that the call allocated, which got no handle.
    pub(super) fn created_without_handle(&self) -> Option<ObjectId> {
        self.allocated.as_ref().and_then(|(_, created)| *created)
    }

    pub(super) fn end_call(&mut self) {
        self.held.clear();
        self.mapped.clear();
        self.prepared.clear();
        self.serial = false;
    }
}

impl File for GuestFile {
    type Vms = Vms<Ref>;
    type Pinned = Rc<CallerMemory>;

    fn vms<R>(&mut self, f: impl FnOnce(&mut Vms<Ref>) -> R) -> R {
        f(&mut self.vms)
    }

    fn serialize(&mut self) -> Result<(), Errno> {
        if !std::mem::replace(&mut self.serial, true) {
            self.serialized += 1;
        }
        if let Some((vm, queue)) = self.bind_queue_recorded_while_serializing.take() {
            self.vms.get(vm).unwrap().bind_queue = Some(queue);
            assert!(self.bind_queues.insert(queue), "{queue:?} is new");
        }
        Ok(())
    }

    fn object(&mut self, handle: u32) -> Result<ObjectId, Errno> {
        let (object, _) = self.handles.get(&handle).ok_or(Errno::ENOENT)?;
        let id = object.id(self.session.0)?;
        self.held.push(object.clone());
        Ok(id)
    }

    fn held(&mut self, id: ObjectId) -> Option<Ref> {
        let session = self.session.0;
        let mut held = self.held.iter();
        held.find(|object| object.id(session) == Ok(id)).cloned()
    }

    fn allocate<B: Buffer>(&mut self, new: NewObject, list: &mut B) -> Result<(), Errno> {
        assert!(self.allocated.replace((new, None)).is_none());
        let run = PageRun {
            addr: PAGES,
            len: new.size,
        };
        match new.residence {
            Residence::GuestRam => pages::push(list, &[run]).map_err(|_| Errno::ENOMEM),
            Residence::Host => Ok(()),
        }
    }

    fn created(&mut self, id: ObjectId) {
        let (_, created) = self.allocated.as_mut().unwrap();
        *created = Some(id);
    }

    fn caller_memory<B: Buffer>(
        &mut self,
        memory: CallerMemory,
        list: &mut B,
    ) -> Result<CallerObject<Rc<CallerMemory>>, Errno> {
        let objects = self.of_memory.iter().filter_map(Weak::upgrade);
        for object in objects {
            let pinned = object.pages.as_ref().unwrap();
            if let Some(shared) = shared(pinned.addr(), pinned.size(), memory).filter(|s| s.whole) {
                let mapped = MemoryObject {
                    object: object.id(self.session.0)?.0,
                    offset: shared.offset,
                };
                self.mapped.push((memory, mapped));
                self.held.push(object);
                return Ok(CallerObject::Mapped(mapped));
            }
        }
        if let Some(errno) = self.pin_failure {
            return Err(errno);
        }
        let runs = user_pages(memory.pages().get());
        pages::push(list, &runs).map_err(|_| Errno::ENOMEM)?;
        let pins = Rc::new(memory);
        self.pins.push(Rc::downgrade(&pins));
        Ok(CallerObject::Pinned(pins))
    }

    fn memory_created(
        &mut self,
        pinned: Rc<CallerMemory>,
        session: SessionId,
        id: ObjectId,
    ) -> Result<(), Errno> {
        let memory = *pinned;
        let home = SessionObject {
            session,
            object: id,
        };
        let object = TestObject::new(home, None, Some(pinned));
        self.of_memory.push(Rc::downgrade(&object));
        self.held.push(object);
        let mapped = MemoryObject {
            object: id.0,
            offset: 0,
        };
        self.mapped.push((memory, mapped));
        Ok(())
    }

    fn caller_object(&mut self, memory: CallerMemory) -> Option<MemoryObject> {
        let mut mapped = self.mapped.iter().rev();
        mapped
            .find(|(of, _)| *of == memory)
            .map(|(_, object)| *object)
    }

    fn driver_state(&mut self) -> DriverState {
        self.state
    }

    fn set_driver_state(&mut self, state: DriverState) {
        self.state = state;
    }

    fn handle(&mut self) -> Result<u32, Errno> {
        if let Some(errno) = self.handle_failure {
            return Err(errno);
        }
        let (new, id) = self.allocated.take().unwrap();
        let home = SessionObject {
            session: self.session.0,
            object: id.unwrap(),
        };
        let object = TestObject::new(home, new.export_refused, None);
        Ok(self.insert(object, new.size))
    }

    fn object_fact(&mut self, object: FactObject, fact: ObjectFact) -> Result<u64, Errno> {
        if let Some(errno) = self.fact_failure {
            return Err(errno);
        }
        let (handle, size) = match object {
            FactObject::New => {
                let (new, _) = self.allocated.as_ref().ok_or(Errno::EIO)?;
                (self.next_handle(), new.size)
            }
            FactObject::Handle(handle) => {
                let (_, size) = self.handles.get(&handle).ok_or(Errno::ENOENT)?;
                (handle, *size)
            }
        };
        Ok(match fact {
            ObjectFact::MmapOffset => mmap_offset(handle),
            ObjectFact::Size => size,
        })
    }

    fn device_fact(&mut self, _: DeviceFact) -> Result<u32, Errno> {
        unreachable!("an xe call names no fact of the device")
    }

    fn character_file(&mut self, fd: u32) -> Result<Option<SessionId>, Errno> {
        Ok(self.character_files.get(&fd).copied())
    }

    fn queue(&mut self, queue: QueueId) -> Result<Queue, Errno> {
        self.queues.get(&queue).copied().ok_or(Errno::ENOENT)
    }

    fn queue_banned(&mut self, queue: QueueId) -> Result<bool, Errno> {
        if !self.queues.contains_key(&queue) {
            return Err(Errno::ENOENT);
        }
        Ok(self.banned_queues.contains(&queue))
    }

    fn ban_queue(&mut self, queue: QueueId) {
        if self.queues.contains_key(&queue) {
            let _already_banned = self.banned_queues.insert(queue);
        }
    }

    fn reserve_queue(&mut self) -> Result<(), Errno> {
        self.room = true;
        Ok(())
    }

    fn add_queue(&mut self, id: QueueId, queue: Queue) -> Result<(), Errno> {
        assert!(
            std::mem::take(&mut self.room),
            "the call made room for its queue"
        );
        assert!(
            !self.bind_queues.contains(&id),
            "{id:?} must not collide with a bind queue"
        );
        assert!(self.queues.insert(id, queue).is_none(), "{id:?} is new");
        Ok(())
    }

    fn add_bind_queue(&mut self, id: QueueId) -> Result<(), Errno> {
        assert!(
            std::mem::take(&mut self.room),
            "the call made room for its bind queue"
        );
        if let Some(errno) = self.bind_queue_failure {
            return Err(errno);
        }
        assert!(
            !self.queues.contains_key(&id),
            "{id:?} must not collide with a user queue"
        );
        assert!(self.bind_queues.insert(id), "{id:?} is new");
        Ok(())
    }

    fn idle(&mut self, queue: QueueId) -> Result<(), Errno> {
        self.idled.push(queue);
        Ok(())
    }

    fn wait_fence(&mut self, fence: Fence) -> Result<(), Errno> {
        self.waited_fences.push(fence);
        if let Some(errno) = self.wait_fence_error {
            return Err(errno);
        }
        Ok(())
    }

    fn remove_queue(&mut self, queue: QueueId) {
        let _absent_queue_is_a_no_op_as_in_the_guest_module = self.queues.remove(&queue);
        let _absent_bind_queue_is_a_no_op = self.bind_queues.remove(&queue);
        let _removed_ban = self.banned_queues.remove(&queue);
        self.removed.push(queue);
    }

    fn host_fence(&mut self, handle: u32, _: Option<u64>) -> Result<Option<Fence>, Errno> {
        Ok(self.pending.get(&handle).copied())
    }

    fn wait(&mut self, handle: u32, point: Option<u64>) -> Result<(), Errno> {
        self.waited.push((handle, point));
        Ok(())
    }

    fn signal(&mut self, handle: u32, point: Option<u64>) -> Result<(), Errno> {
        if handle == 0 {
            return Err(Errno::ENOENT);
        }
        self.prepared.push((handle, point));
        Ok(())
    }

    fn reserve_proxy(&mut self) -> Result<(), Errno> {
        self.proxy = true;
        Ok(())
    }

    fn signal_all(&mut self, submitted: Submitted) -> Result<(), Errno> {
        let running = matches!(submitted, Submitted::Running { .. });
        if running && !self.prepared.is_empty() && !std::mem::take(&mut self.proxy) {
            return Err(Errno::EIO);
        }
        self.signalled.append(&mut self.prepared);
        self.signalled_with = Some(submitted);
        Ok(())
    }
}
