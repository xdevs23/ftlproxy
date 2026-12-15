// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::marker::PhantomData;
use core::num::NonZeroU64;

use ftlproxy_core::rewrite::ClockId;
use ftlproxy_core::walk::{
    Binding, BoundObject, CallerMemory, CallerSpan, Completion, Dir, Field, Link, MemoryObject,
    Name, Queue, RecordList, Residence, Rule, SubmittedWork, SyncUse, Syncs, Visitor, VmRef, Walk,
};
use ftlproxy_walk::{Counterpart, walk_each, walk_each_record};
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::session::{Fence, ObjectId, QueueId, SessionVm, VmId};
use ftlproxy_wire::{Buffer, Errno};
use zerocopy::{FromBytes, FromZeros, IntoBytes};

use crate::file::{File, VmMap};
use crate::{Facts, UserMemory};

/// Walks a copy of the arguments that is sent: reads the bytes that are sent to the host out of the
/// caller's memory into a segment list, replaces every pointer with 0, puts the ids of the backend
/// in place of the handles of objects, and collects what else the call asks of the guest.
///
/// For both execs and binds, waits on syncobjs backed by an open host fence of the session are
/// forwarded to the host without blocking in the guest; waits on foreign fences run in the guest.
/// Execs forward their user fences (which the GPU writes) to the host, while binds validate and
/// record their caller-memory user fence for the guest to write once the bind completes. Signals of
/// syncobjs take the fence of the submitted point when the submission has a host timeline.
///
/// The call that is sent maps an object in guest RAM whose pages are the pages of memory of the
/// caller that a bind maps in place of that memory.
pub struct Marshal<'a, 'o, M, B, F> {
    memory: &'a mut M,
    segments: &'a mut B,
    file: &'a mut F,
    facts: &'a mut dyn Facts,
    page_size: NonZeroU64,
    returned: usize,
    pass: Pass<'a, 'o, F>,
    intents: Intents,
}

/// What a call is marshalled for.
pub enum Pass<'a, 'o, F> {
    /// The call that queries lengths, which leaves the sync entries and the memory of the caller
    /// that a bind maps alone.
    Lengths,
    /// The call that is sent, which runs the sync entries, and maps the objects that the function
    /// returns for the memory of the caller that a bind maps.
    Sent(&'a mut MemoryObjects<'o, F>),
}

/// Returns the object that a bind maps for memory of the caller with the file `F`, of which the
/// call has a reference from here on to its end.
pub type MemoryObjects<'a, F> = dyn FnMut(&mut F, CallerMemory) -> Result<MemoryObject, Errno> + 'a;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkKind {
    Exec,
    AsyncBind,
    SyncBind,
}

impl WorkKind {
    fn of(work: SubmittedWork) -> WorkKind {
        match work {
            SubmittedWork::Exec { .. } => WorkKind::Exec,
            SubmittedWork::Bind {
                completion: Some(Completion::Syncobj),
                ..
            } => WorkKind::AsyncBind,
            SubmittedWork::Bind { .. } => WorkKind::SyncBind,
        }
    }

    fn signals_timeline(self) -> bool {
        matches!(self, WorkKind::Exec | WorkKind::AsyncBind)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkSync {
    Run,
    Send,
    Wait(Fence),
}

/// What a call asks of the guest besides the bytes that it sends, which [`crate::forward`] does
/// once the walk ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Intents {
    /// What the call creates.
    pub new: Option<New>,
    /// The VM of a bind.
    pub vm: Option<SessionVm>,
    /// The number of the operations of a bind.
    pub operations: usize,
    /// Whether the call changes the binding records or the VMs of the file.
    pub records: bool,
    /// Whether the call changes what the host has for the file.
    pub changes: bool,
    /// The user fence that the call writes once it succeeded.
    pub user_fence: Option<UserFence>,
    /// Whether the call signals syncobjs with the fence of the point of the work that it
    /// submits, which its reply must have.
    pub signals_point: bool,
    /// The queue that the call destroys.
    pub closed_queue: Option<QueueId>,
    /// The VM that the call destroys.
    pub closed_vm: Option<VmId>,
}

/// What a call creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum New {
    /// An object.
    Object(NewObject),
    /// A VM.
    Vm,
    /// A queue.
    Queue,
}

/// An object that a call creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NewObject {
    /// Its size in bytes.
    pub size: u64,
    /// Where its pages are.
    pub residence: Residence,
    /// The error number with which the driver refuses to export it as a dma-buf, if it refuses.
    pub export_refused: Option<Errno>,
}

/// A user fence: the value that a call writes to the address once it succeeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserFence {
    /// The address in the memory of the caller.
    pub addr: u64,
    /// The value.
    pub value: u64,
}

impl<'a, 'o, M: UserMemory, B: Buffer + Default, F: File> Marshal<'a, 'o, M, B, F> {
    /// A marshaller for `pass` that reads `memory` and appends to the segment list `segments`,
    /// with the objects, syncobjs and VMs of `file` and the guest facts `facts`.
    pub fn new(
        memory: &'a mut M,
        segments: &'a mut B,
        file: &'a mut F,
        facts: &'a mut dyn Facts,
        pass: Pass<'a, 'o, F>,
    ) -> Marshal<'a, 'o, M, B, F> {
        let page_size = facts.page_size();
        Marshal {
            memory,
            segments,
            file,
            facts,
            page_size,
            returned: 0,
            pass,
            intents: Intents::default(),
        }
    }

    /// The length of the segment list that can return for the walked arguments.
    #[must_use]
    pub fn returned(&self) -> usize {
        self.returned
    }

    /// What the walked call asks of the guest.
    #[must_use]
    pub fn intents(&self) -> Intents {
        self.intents
    }

    fn structs<W: Walk>(&mut self, addr: u64, count: u32) -> Result<(), Errno> {
        self.marshal_structs::<W>(count, |_, index| {
            addr.checked_add((index * size_of::<W::Struct>()) as u64)
                .ok_or(Errno::EFAULT)
        })
    }

    fn marshal_structs<W: Walk>(
        &mut self,
        count: u32,
        mut element_addr: impl FnMut(&mut M, usize) -> Result<u64, Errno>,
    ) -> Result<(), Errno> {
        let size = size_of::<W::Struct>();
        let len = (count as usize).checked_mul(size).ok_or(Errno::ENOMEM)?;
        let len = u32::try_from(len).map_err(|_| Errno::ENOMEM)?;
        let start = self.segments.len() + segment::encoded_len(0);
        let _filled_below = segment::push(self.segments, len).map_err(|_| Errno::ENOMEM)?;
        for index in 0..count as usize {
            let at = element_addr(self.memory, index)?;
            let mut s = W::Struct::new_zeroed();
            self.memory
                .read(at, s.as_mut_bytes())
                .map_err(|_| Errno::EFAULT)?;
            self.inline::<W>(&mut s)?;
            let offset = start + index * size;
            let target = self.segments.get_mut(offset..).ok_or(Errno::EIO)?;
            s.write_to_prefix(target).map_err(|_| Errno::EIO)?;
        }
        Ok(())
    }

    fn check_vm(&mut self, vm: Option<SessionVm>, unknown: Errno) -> Result<(), Errno> {
        let vm = vm.ok_or(unknown)?;
        let known = self.file.vms(|vms| vms.get(vm).is_some());
        known.then_some(()).ok_or(unknown)
    }

    fn work_sync<S: Syncs>(
        &mut self,
        entry: &mut S::Struct,
        kind: WorkKind,
        can_forward_wait: bool,
    ) -> Result<WorkSync, Errno> {
        let mut syncs = WorkSyncs {
            file: &mut *self.file,
            memory: &mut *self.memory,
            user_fence: &mut self.intents.user_fence,
            kind,
            can_forward_wait,
            sync: WorkSync::Run,
            signals: false,
        };
        S::walk(entry, &mut syncs)?;
        self.intents.signals_point |= syncs.signals;
        Ok(syncs.sync)
    }
}

impl<M: UserMemory, B: Buffer + Default, F: File> Visitor for Marshal<'_, '_, M, B, F> {
    type Error = Errno;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), Errno> {
        if *timeout_ns == 0 || *timeout_ns == u64::MAX {
            return Ok(());
        }
        let now = self.facts.clock(ClockId::Monotonic)?;
        *timeout_ns = (*timeout_ns).saturating_sub(now).min(u64::MAX - 1);
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), Errno> {
        let addr = core::mem::take(ptr);
        if len == 0 {
            return Ok(());
        }
        if dir.sends() {
            let bytes = segment::push(self.segments, len).map_err(|_| Errno::ENOMEM)?;
            self.memory.read(addr, bytes).map_err(|_| Errno::EFAULT)?;
        }
        if dir.returns() {
            self.returned += segment::encoded_len(len);
        }
        Ok(())
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        let addr = core::mem::take(ptr);
        if count == 0 {
            return Ok(());
        }
        if dir.returns() {
            let len = (count as usize).checked_mul(size_of::<W::Struct>());
            let len = len.and_then(|len| u32::try_from(len).ok());
            self.returned += segment::encoded_len(len.ok_or(Errno::ENOMEM)?);
        }
        if dir.sends() {
            self.structs::<W>(addr, count)?;
        }
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, ptr: &mut u64, count: u32) -> Result<(), Errno> {
        let addr = core::mem::take(ptr);
        if count == 0 {
            return Ok(());
        }
        self.marshal_structs::<W>(count, |memory, index| read_ptr(memory, addr, index))
    }

    fn chain<L: Link>(&mut self, ptr: &mut u64) -> Result<(), Errno> {
        let mut next = core::mem::take(ptr);
        let mut links = B::default();
        let mut count = 0;
        while next != 0 {
            if count == L::MAX_LINKS {
                return Err(Errno::E2BIG);
            }
            let mut link = L::Struct::new_zeroed();
            self.memory
                .read(next, link.as_mut_bytes())
                .map_err(|_| Errno::EFAULT)?;
            self.inline::<L>(&mut link)?;
            next = core::mem::take(L::next(&mut link));
            links.append(link.as_bytes()).map_err(|_| Errno::ENOMEM)?;
            count += 1;
        }
        segment::append(self.segments, &links).map_err(|_| Errno::ENOMEM)
    }

    fn syncs<S: Syncs>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        let kind = WorkKind::of(work);
        if kind.signals_timeline() {
            self.intents.changes = true;
        }
        let addr = core::mem::take(ptr);
        let entries = core::mem::take(count);
        if let Pass::Lengths = self.pass {
            return Ok(());
        }
        let size = size_of::<S::Struct>() as u64;
        let mut sent = B::default();
        let mut sent_count = 0u32;
        if let Some(max) = S::MAX_HOST_SYNCS
            && entries > max
        {
            let mut raw = B::default();
            let mut forwarded_sends = 0u32;
            for index in 0..u64::from(entries) {
                let mut entry = S::Struct::new_zeroed();
                let at = addr.checked_add(index * size).ok_or(Errno::EFAULT)?;
                self.memory
                    .read(at, entry.as_mut_bytes())
                    .map_err(|_| Errno::EFAULT)?;
                if let Err(rule) = S::check(&entry, work) {
                    return self.deny(rule);
                }
                if kind == WorkKind::Exec {
                    let mut counter = CountExecSends::default();
                    S::walk(&mut entry, &mut counter)?;
                    forwarded_sends = forwarded_sends
                        .checked_add(counter.sends)
                        .ok_or(Errno::EINVAL)?;
                }
                raw.append(entry.as_bytes()).map_err(|_| Errno::ENOMEM)?;
            }
            if forwarded_sends > max {
                return Err(Errno::EINVAL);
            }
            let wait_budget = max - forwarded_sends;
            let mut forwarded_waits = 0u32;
            for chunk in raw.chunks_exact(size_of::<S::Struct>()) {
                let mut entry = S::Struct::read_from_bytes(chunk).map_err(|_| Errno::EIO)?;
                let can_forward_wait = forwarded_waits < wait_budget;
                let host = match self.work_sync::<S>(&mut entry, kind, can_forward_wait)? {
                    WorkSync::Run => continue,
                    WorkSync::Send => entry,
                    WorkSync::Wait(fence) => {
                        forwarded_waits += 1;
                        S::wait_on_queue(fence.queue.get(), fence.point.get())
                    }
                };
                sent.append(host.as_bytes()).map_err(|_| Errno::ENOMEM)?;
                sent_count += 1;
            }
        } else {
            for index in 0..u64::from(entries) {
                let mut entry = S::Struct::new_zeroed();
                let at = addr.checked_add(index * size).ok_or(Errno::EFAULT)?;
                self.memory
                    .read(at, entry.as_mut_bytes())
                    .map_err(|_| Errno::EFAULT)?;
                if let Err(rule) = S::check(&entry, work) {
                    return self.deny(rule);
                }
                let can_forward_wait = S::MAX_HOST_SYNCS.is_none_or(|max| sent_count < max);
                let host = match self.work_sync::<S>(&mut entry, kind, can_forward_wait)? {
                    WorkSync::Run => continue,
                    WorkSync::Send => entry,
                    WorkSync::Wait(fence) => S::wait_on_queue(fence.queue.get(), fence.point.get()),
                };
                sent.append(host.as_bytes()).map_err(|_| Errno::ENOMEM)?;
                sent_count += 1;
            }
        }
        *count = sent_count;
        if sent_count != 0 {
            segment::append(self.segments, &sent).map_err(|_| Errno::ENOMEM)?;
        }
        Ok(())
    }

    fn record_list<R: RecordList>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        let exec = matches!(work, SubmittedWork::Exec { .. });
        if exec {
            self.intents.changes = true;
        }
        let addr = core::mem::take(ptr);
        let entries = core::mem::take(count);
        if let Pass::Lengths = self.pass {
            return Ok(());
        }
        let mut kept_records = B::default();
        let mut nested_segments = B::default();
        let mut queue_waits = B::default();
        let mut kept_count = 0u32;
        let mut wait_count = 0u32;
        for index in 0..entries as usize {
            let at = read_ptr(self.memory, addr, index)?;
            let mut record = R::Record::new_zeroed();
            self.memory
                .read(at, record.as_mut_bytes())
                .map_err(|_| Errno::EFAULT)?;
            if R::is_sync(&record) {
                let mut syncs = RecordSyncs {
                    memory: &mut *self.memory,
                    file: &mut *self.file,
                    waits: &mut queue_waits,
                    wait_count: &mut wait_count,
                    exec,
                    signals: false,
                    record_list: PhantomData::<R>,
                };
                R::walk_record(&mut record, &mut syncs, work)?;
                self.intents.signals_point |= syncs.signals;
                continue;
            }
            let pass = match &mut self.pass {
                Pass::Lengths => Pass::Lengths,
                Pass::Sent(memory_objects) => Pass::Sent(&mut **memory_objects),
            };
            let mut nested = Marshal {
                memory: &mut *self.memory,
                segments: &mut nested_segments,
                file: &mut *self.file,
                facts: &mut *self.facts,
                page_size: self.page_size,
                returned: self.returned,
                pass,
                intents: self.intents,
            };
            R::walk_record(&mut record, &mut nested, work)?;
            self.returned = nested.returned;
            self.intents = nested.intents;
            kept_records
                .append(record.as_bytes())
                .map_err(|_| Errno::ENOMEM)?;
            kept_count = kept_count.checked_add(1).ok_or(Errno::ENOMEM)?;
        }
        if wait_count != 0 {
            let mut wait_record = R::wait_record(wait_count);
            *R::payload_ptr(&mut wait_record) = 0;
            kept_records
                .append(wait_record.as_bytes())
                .map_err(|_| Errno::ENOMEM)?;
            segment::append(&mut nested_segments, &queue_waits).map_err(|_| Errno::ENOMEM)?;
            kept_count = kept_count.checked_add(1).ok_or(Errno::ENOMEM)?;
        }
        *count = kept_count;
        if kept_count != 0 {
            segment::append(self.segments, &kept_records).map_err(|_| Errno::ENOMEM)?;
            self.segments
                .append(&nested_segments)
                .map_err(|_| Errno::ENOMEM)?;
        }
        Ok(())
    }

    fn completion(&mut self, vm: VmRef, unknown: Errno) -> Result<Option<Completion>, Errno> {
        let vm = vm.session_vm().ok_or(unknown)?;
        let completion = self.file.vms(|vms| vms.get(vm).map(|vm| vm.completion));
        completion.map(Some).ok_or(unknown)
    }

    fn file_vm(&mut self) -> Result<(), Errno> {
        self.check_vm(Some(SessionVm::OfFile), Errno::EINVAL)?;
        self.intents.vm = Some(SessionVm::OfFile);
        Ok(())
    }

    fn queue(&mut self, queue: u32, unknown: Errno) -> Result<Option<Queue>, Errno> {
        let queue = QueueId::new(queue).ok_or(unknown)?;
        self.file
            .queue(queue)
            .map(Some)
            .map_err(|errno| match errno {
                Errno::ENOENT => unknown,
                other => other,
            })
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Errno> {
        match name {
            Name::NewObject {
                size,
                residence,
                vm,
                unknown,
                export_refused,
            } => {
                if !size.is_multiple_of(self.page_size.get()) {
                    return Err(Errno::EINVAL);
                }
                if let Some(vm) = vm {
                    self.check_vm(vm.session_vm(), unknown)?;
                }
                let intents = &mut self.intents;
                intents.changes = true;
                intents.new = Some(New::Object(NewObject {
                    size,
                    residence,
                    export_refused,
                }));
            }
            Name::Object => *field = self.file.object(*field)?.get(),
            Name::ClosedObject => return Err(Errno::EINVAL),
            Name::Vm { unknown } => {
                self.intents.vm = Some(SessionVm::Created(VmId::new(*field).ok_or(unknown)?));
            }
            Name::NewVm { .. } => {
                let intents = &mut self.intents;
                intents.changes = true;
                intents.records = true;
                intents.new = Some(New::Vm);
            }
            Name::ClosedVm { .. } => {
                let intents = &mut self.intents;
                intents.changes = true;
                intents.records = true;
                intents.closed_vm = VmId::new(*field);
            }
            Name::NewQueue { vm, unknown, .. } => {
                self.check_vm(vm.session_vm(), unknown)?;
                let intents = &mut self.intents;
                intents.changes = true;
                intents.new = Some(New::Queue);
            }
            Name::ClosedQueue { .. } => {
                let intents = &mut self.intents;
                intents.changes = true;
                intents.closed_queue = QueueId::new(*field);
            }
            Name::VmAttributes { .. } | Name::Queue { .. } => {}
        }
        Ok(())
    }

    fn binds(&mut self, object: BoundObject<'_>, _: Binding) -> Result<(), Errno> {
        if self.intents.vm.is_none() {
            return Err(Errno::EINVAL);
        }
        match object {
            BoundObject::Handle(handle) if *handle != 0 => {
                *handle = self.file.object(*handle)?.get();
            }
            BoundObject::Handle(_) | BoundObject::Memory(_) => {}
        }
        let intents = &mut self.intents;
        intents.changes = true;
        intents.records = true;
        intents.operations += 1;
        Ok(())
    }

    fn memory_object(&mut self, memory: CallerSpan) -> Result<Option<MemoryObject>, Errno> {
        let memory = memory.in_pages_of(self.page_size).ok_or(Errno::EINVAL)?;
        match &mut self.pass {
            Pass::Lengths => Ok(None),
            Pass::Sent(memory_objects) => memory_objects(self.file, memory).map(Some),
        }
    }

    fn mutates_session(&mut self) {
        self.intents.changes = true;
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Errno> {
        Err(rule.errno())
    }
}

#[derive(Default)]
struct CountExecSends {
    sends: u32,
}

impl Visitor for CountExecSends {
    type Error = Errno;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncs<S: Syncs>(&mut self, _: &mut u64, _: &mut u32, _: SubmittedWork) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn binds(&mut self, _: BoundObject<'_>, _: Binding) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncobj(&mut self, _: &mut u32, _: Option<&mut u64>, _: SyncUse) -> Result<(), Errno> {
        Ok(())
    }

    fn user_fence(&mut self, _: &mut u64, _: &mut u64) -> Result<(), Errno> {
        self.sends = self.sends.checked_add(1).ok_or(Errno::EINVAL)?;
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Errno> {
        Err(rule.errno())
    }
}

struct WorkSyncs<'a, M, F> {
    file: &'a mut F,
    memory: &'a mut M,
    user_fence: &'a mut Option<UserFence>,
    kind: WorkKind,
    can_forward_wait: bool,
    sync: WorkSync,
    signals: bool,
}

impl<M: UserMemory, F: File> Visitor for WorkSyncs<'_, M, F> {
    type Error = Errno;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncs<S: Syncs>(&mut self, _: &mut u64, _: &mut u32, _: SubmittedWork) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn binds(&mut self, _: BoundObject<'_>, _: Binding) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncobj(
        &mut self,
        handle: &mut u32,
        point: Option<&mut u64>,
        sync_use: SyncUse,
    ) -> Result<(), Errno> {
        let point = point.map(|point| *point);
        match sync_use {
            SyncUse::Wait => {
                if self.can_forward_wait
                    && let Some(fence) = self.file.host_fence(*handle, point)?
                {
                    self.sync = WorkSync::Wait(fence);
                } else {
                    self.file.wait(*handle, point)?;
                }
            }
            SyncUse::Signal => {
                self.signals |= self.kind.signals_timeline();
                self.file.signal(*handle, point)?;
            }
        }
        Ok(())
    }

    fn user_fence(&mut self, addr: &mut u64, value: &mut u64) -> Result<(), Errno> {
        if self.kind == WorkKind::Exec {
            self.sync = WorkSync::Send;
            return Ok(());
        }
        if self.user_fence.is_some() {
            return Err(Errno::EINVAL);
        }
        self.memory
            .accessible(*addr, size_of::<u64>())
            .map_err(|_| Errno::EFAULT)?;
        *self.user_fence = Some(UserFence {
            addr: *addr,
            value: *value,
        });
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Errno> {
        Err(rule.errno())
    }
}

struct RecordSyncs<'a, M, B, F, R> {
    memory: &'a mut M,
    file: &'a mut F,
    waits: &'a mut B,
    wait_count: &'a mut u32,
    exec: bool,
    signals: bool,
    record_list: PhantomData<R>,
}

impl<M: UserMemory, B: Buffer, F: File, R: RecordList> Visitor for RecordSyncs<'_, M, B, F, R> {
    type Error = Errno;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        if dir.returns() {
            return Err(Errno::EINVAL);
        }
        let addr = *ptr;
        let size = size_of::<W::Struct>() as u64;
        for index in 0..u64::from(count) {
            let offset = index.checked_mul(size).ok_or(Errno::EFAULT)?;
            let at = addr.checked_add(offset).ok_or(Errno::EFAULT)?;
            let mut entry = W::Struct::new_zeroed();
            self.memory
                .read(at, entry.as_mut_bytes())
                .map_err(|_| Errno::EFAULT)?;
            self.inline::<W>(&mut entry)?;
        }
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, ptr: &mut u64, count: u32) -> Result<(), Errno> {
        let addr = *ptr;
        for index in 0..count as usize {
            let at = read_ptr(self.memory, addr, index)?;
            let mut entry = W::Struct::new_zeroed();
            self.memory
                .read(at, entry.as_mut_bytes())
                .map_err(|_| Errno::EFAULT)?;
            self.inline::<W>(&mut entry)?;
        }
        Ok(())
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncs<S: Syncs>(&mut self, _: &mut u64, _: &mut u32, _: SubmittedWork) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn record_list<RL: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn binds(&mut self, _: BoundObject<'_>, _: Binding) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncobj(
        &mut self,
        handle: &mut u32,
        point: Option<&mut u64>,
        sync_use: SyncUse,
    ) -> Result<(), Errno> {
        let point = point.map(|point| *point);
        match sync_use {
            SyncUse::Wait if self.exec => match self.file.host_fence(*handle, point)? {
                Some(fence) => {
                    let entry = R::wait_entry(fence.queue.get(), fence.point.get());
                    self.waits
                        .append(entry.as_bytes())
                        .map_err(|_| Errno::ENOMEM)?;
                    *self.wait_count = self.wait_count.checked_add(1).ok_or(Errno::ENOMEM)?;
                }
                None => self.file.wait(*handle, point)?,
            },
            SyncUse::Wait => self.file.wait(*handle, point)?,
            SyncUse::Signal => {
                self.signals |= self.exec;
                self.file.signal(*handle, point)?;
            }
        }
        Ok(())
    }

    fn user_fence(&mut self, _: &mut u64, _: &mut u64) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Errno> {
        Err(rule.errno())
    }
}

fn read_ptr<M: UserMemory>(memory: &mut M, table: u64, index: usize) -> Result<u64, Errno> {
    let offset = (index as u64)
        .checked_mul(size_of::<u64>() as u64)
        .ok_or(Errno::EFAULT)?;
    let at = table.checked_add(offset).ok_or(Errno::EFAULT)?;
    let mut ptr = 0u64;
    memory
        .read(at, ptr.as_mut_bytes())
        .map_err(|_| Errno::EFAULT)?;
    Ok(ptr)
}

fn zero<T: Field>(field: &T) -> Result<(), Errno> {
    field.is_zero().then_some(()).ok_or(Errno::EINVAL)
}

/// Walks the caller's own arguments against the result of the call: writes the returned bytes
/// into the caller's memory at the caller's pointers, and makes the returned struct the result,
/// with the caller's values put back into the pointers, the handles of objects and the fields that
/// must be 0. A call that succeeded also takes effect in the guest: its VMs and their binding
/// records follow what it did on the host, and its new object gets a handle as the last step.
///
/// The walk reads the caller's struct, whose lengths and pointers are unchanged until the walk
/// ends, so the lengths that the walk passes are the ones the call was marshalled with. The walk
/// changes the fields of an operation that maps memory of the caller into a map of the object that
/// the call mapped in its place, and [`Visitor::replaced`] puts the values of the caller of those
/// fields into the returned struct. The structs of arrays are read from the segments that were
/// sent, where their objects have the ids of the backend.
pub struct Unmarshal<'a, M, F> {
    memory: &'a mut M,
    file: &'a mut F,
    page_size: NonZeroU64,
    sent_args: &'a [u8],
    returned_args: Counterpart<'a>,
    segments: Option<Segments<'a>>,
    sent: Segments<'a>,
    vm: Option<SessionVm>,
    new_handle: Option<usize>,
    bind_queue: Option<QueueId>,
}

impl<'a, M: UserMemory, F: File> Unmarshal<'a, M, F> {
    /// An unmarshaller that writes `memory`, with the objects and VMs of `file`, on a machine with
    /// pages of `page_size` bytes, the marshalled argument struct `sent_args` that was sent to the
    /// host, the returned argument struct `returned_args`, the returned segments, which a failed
    /// call has none of, and the segment list `sent` that the call was sent with.
    pub fn new(
        memory: &'a mut M,
        file: &'a mut F,
        page_size: NonZeroU64,
        sent_args: &'a [u8],
        returned_args: &'a mut [u8],
        segments: Option<Segments<'a>>,
        sent: &'a mut [u8],
    ) -> Unmarshal<'a, M, F> {
        Unmarshal {
            memory,
            file,
            page_size,
            sent_args,
            returned_args: Counterpart::new(returned_args),
            segments,
            sent: Segments::new(sent),
            vm: None,
            new_handle: None,
            bind_queue: None,
        }
    }

    pub(crate) fn with_bind_queue(mut self, bind_queue: Option<QueueId>) -> Self {
        self.bind_queue = bind_queue;
        self
    }

    fn keep<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        self.returned_args.copy(field).ok_or(Errno::EIO)
    }

    fn returned_value<T: Field>(&self, field: &T) -> Result<T, Errno> {
        self.returned_args.get(field).ok_or(Errno::EIO)
    }

    fn sent_value<T: Field>(&self, field: &T) -> Result<T, Errno> {
        let offset = self.returned_args.offset(field).ok_or(Errno::EIO)?;
        let bytes = self.sent_args.get(offset..).ok_or(Errno::EIO)?;
        let (value, _) = T::read_from_prefix(bytes).map_err(|_| Errno::EIO)?;
        Ok(value)
    }

    fn succeeded(&self) -> bool {
        self.segments.is_some()
    }

    fn write_back(&mut self, addr: u64, len: u32, dir: Dir) -> Result<(), Errno> {
        let Some(segments) = self.segments.as_mut() else {
            return Ok(());
        };
        if len == 0 || !dir.returns() {
            return Ok(());
        }
        let bytes = segments.next().ok_or(Errno::EIO)?.map_err(|_| Errno::EIO)?;
        if bytes.len() != len as usize {
            return Err(Errno::EIO);
        }
        self.memory.write(addr, bytes).map_err(|_| Errno::EFAULT)
    }

    fn next_sent(&mut self) -> Result<&'a mut [u8], Errno> {
        self.sent.next().ok_or(Errno::EIO)?.map_err(|_| Errno::EIO)
    }

    fn skip_sent(&mut self) -> Result<(), Errno> {
        match self.sent.next() {
            Some(Ok(_)) => Ok(()),
            Some(Err(_)) | None => Err(Errno::EIO),
        }
    }

    fn record(&mut self, object: u32, binding: Binding) -> Result<(), Errno> {
        let object = ObjectId::new(object)
            .map(|id| self.file.held(id).ok_or(Errno::EIO))
            .transpose()?;
        let vm = self.vm.ok_or(Errno::EIO)?;
        self.file.vms(|vms| {
            let vm = vms.get(vm).ok_or(Errno::EIO)?;
            vm.bindings
                .apply(object, binding)
                .map_err(|_| Errno::ENOMEM)
        })
    }
}

impl<M: UserMemory, F: File> Visitor for Unmarshal<'_, M, F> {
    type Error = Errno;

    fn args<W: Walk>(&mut self, s: &mut W::Struct) -> Result<(), Errno> {
        self.returned_args.place(s);
        W::walk(s, self)?;
        if self.segments.as_mut().and_then(Iterator::next).is_some() {
            return Err(Errno::EIO);
        }
        if let Some(at) = self.new_handle {
            let handle = self.file.handle()?;
            self.returned_args.set(at, &handle).ok_or(Errno::EIO)?;
        }
        *s = W::Struct::read_from_bytes(self.returned_args.bytes()).map_err(|_| Errno::EIO)?;
        Ok(())
    }

    fn returned<W: Walk>(&mut self, out: &mut W::Struct) -> Result<(), Errno> {
        W::walk(out, self)?;
        if self.succeeded() {
            self.returned_args.hold(out).ok_or(Errno::EIO)?;
        }
        Ok(())
    }

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), Errno> {
        self.keep(timeout_ns)
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        self.keep(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        self.keep(field)
    }

    fn blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), Errno> {
        self.keep(ptr)?;
        if len != 0 && dir.sends() {
            self.skip_sent()?;
        }
        self.write_back(*ptr, len, dir)
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        self.keep(ptr)?;
        let len = (count as usize).checked_mul(size_of::<W::Struct>());
        let len = len
            .and_then(|len| u32::try_from(len).ok())
            .ok_or(Errno::EIO)?;
        if len != 0 && dir.sends() {
            let sent = self.next_sent()?;
            let mut records = Records(self);
            walk_each::<W, _>(sent, &mut records).map_err(|error| error.or_size(Errno::EIO))?;
        }
        self.write_back(*ptr, len, dir)
    }

    fn pointers<W: Walk>(&mut self, ptr: &mut u64, count: u32) -> Result<(), Errno> {
        self.keep(ptr)?;
        if count != 0 {
            let sent = self.next_sent()?;
            let mut records = Records(self);
            walk_each::<W, _>(sent, &mut records).map_err(|error| error.or_size(Errno::EIO))?;
        }
        Ok(())
    }

    fn chain<L: Link>(&mut self, ptr: &mut u64) -> Result<(), Errno> {
        self.keep(ptr)?;
        self.skip_sent()
    }

    fn syncs<S: Syncs>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        if self.sent_value(count)? != 0 {
            self.skip_sent()?;
        }
        self.keep(ptr)?;
        self.keep(count)
    }

    fn record_list<R: RecordList>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        if self.sent_value(count)? != 0 {
            let sent = self.next_sent()?;
            let mut records = Records(self);
            walk_each_record::<R, _>(sent, &mut records, work)
                .map_err(|error| error.or_size(Errno::EIO))?;
        }
        self.keep(ptr)?;
        self.keep(count)
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Errno> {
        let succeeded = self.succeeded();
        match name {
            Name::NewObject { .. } if succeeded => {
                let id = ObjectId::new(self.returned_value(field)?).ok_or(Errno::EIO)?;
                self.file.created(id);
                self.new_handle = Some(self.returned_args.offset(field).ok_or(Errno::EIO)?);
                self.keep(field)
            }
            Name::Object => self.keep(field),
            Name::Vm { .. } => {
                self.vm = VmId::new(*field).map(SessionVm::Created);
                Ok(())
            }
            Name::NewVm { completion } if succeeded => {
                let vm = VmId::new(self.returned_value(field)?).ok_or(Errno::EIO)?;
                let bind_queue = self.bind_queue;
                if let Some(queue) = bind_queue {
                    self.file.add_bind_queue(queue)?;
                }
                let inserted: Result<(), ftlproxy_wire::OutOfMemory> = self.file.vms(|vms| {
                    vms.insert(SessionVm::Created(vm), completion)?;
                    if let Some(queue) = bind_queue
                        && let Some(entry) = vms.get(SessionVm::Created(vm))
                    {
                        entry.bind_queue = Some(queue);
                    }
                    Ok(())
                });
                inserted.map_err(|_| Errno::ENOMEM)
            }
            Name::ClosedVm { .. } if succeeded => {
                if let Some(vm) = VmId::new(*field) {
                    let bind_queue = self.file.vms(|vms| {
                        let queue = vms
                            .get(SessionVm::Created(vm))
                            .and_then(|entry| entry.bind_queue);
                        vms.remove(SessionVm::Created(vm));
                        queue
                    });
                    if let Some(queue) = bind_queue {
                        self.file.remove_queue(queue);
                    }
                }
                Ok(())
            }
            Name::NewQueue { vm, state, .. } if succeeded => {
                let id = QueueId::new(self.returned_value(field)?).ok_or(Errno::EIO)?;
                let vm = vm.session_vm().ok_or(Errno::EIO)?;
                let completion = self.file.vms(|vms| vms.get(vm).map(|vm| vm.completion));
                let completion = completion.ok_or(Errno::EIO)?;
                let queue = Queue { state, completion };
                self.file.add_queue(id, queue)
            }
            Name::ClosedQueue { .. } if succeeded => {
                if let Some(queue) = QueueId::new(*field) {
                    self.file.remove_queue(queue);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn file_vm(&mut self) -> Result<(), Errno> {
        self.vm = Some(SessionVm::OfFile);
        Ok(())
    }

    fn binds(&mut self, object: BoundObject<'_>, binding: Binding) -> Result<(), Errno> {
        match object {
            BoundObject::Handle(handle) => {
                if self.succeeded() {
                    let id = self.returned_value(handle)?;
                    self.record(id, binding)?;
                }
                self.keep(handle)
            }
            BoundObject::Memory(id) if self.succeeded() => self.record(id.get(), binding),
            BoundObject::Memory(_) => Ok(()),
        }
    }

    fn memory_object(&mut self, memory: CallerSpan) -> Result<Option<MemoryObject>, Errno> {
        let memory = memory.in_pages_of(self.page_size).ok_or(Errno::EIO)?;
        self.file.caller_object(memory).map(Some).ok_or(Errno::EIO)
    }

    fn replaced<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        self.keep(field)
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Errno> {
        Err(Errno::EIO)
    }
}

struct Records<'r, 'a, M, F>(&'r mut Unmarshal<'a, M, F>);

impl<M: UserMemory, F: File> Visitor for Records<'_, '_, M, F> {
    type Error = Errno;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), Errno> {
        Ok(())
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), Errno> {
        Ok(())
    }

    fn blob(&mut self, _: &mut u64, len: u32, dir: Dir) -> Result<(), Errno> {
        if dir.returns() {
            return Err(Errno::EIO);
        }
        if len != 0 && dir.sends() {
            self.0.skip_sent()?;
        }
        Ok(())
    }

    fn array<W: Walk>(&mut self, _: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        if dir.returns() {
            return Err(Errno::EIO);
        }
        if count != 0 && dir.sends() {
            let sent = self.0.next_sent()?;
            walk_each::<W, _>(sent, self).map_err(|error| error.or_size(Errno::EIO))?;
        }
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, count: u32) -> Result<(), Errno> {
        if count != 0 {
            let sent = self.0.next_sent()?;
            walk_each::<W, _>(sent, self).map_err(|error| error.or_size(Errno::EIO))?;
        }
        Ok(())
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        Err(Errno::EIO)
    }

    fn syncs<S: Syncs>(&mut self, _: &mut u64, _: &mut u32, _: SubmittedWork) -> Result<(), Errno> {
        Err(Errno::EIO)
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EIO)
    }

    fn binds(&mut self, object: BoundObject<'_>, binding: Binding) -> Result<(), Errno> {
        if !self.0.succeeded() {
            return Ok(());
        }
        match object {
            BoundObject::Handle(id) => self.0.record(*id, binding),
            BoundObject::Memory(id) => self.0.record(id.get(), binding),
        }
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Errno> {
        Err(Errno::EIO)
    }
}
