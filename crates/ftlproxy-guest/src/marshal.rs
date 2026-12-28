// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::marker::PhantomData;
use core::num::NonZeroU64;

use ftlproxy_core::rewrite::ClockId;
use ftlproxy_core::walk::{
    BindQueue, Binding, BoundObject, CallerMemory, CallerSpan, Completion, Dir, FactObject, Field,
    Link, MemoryObject, NO_FILE, Name, ObjectFact, Queue, RecordList, Residence, Rule, SignalSyncs,
    SubmittedWork, SyncArray, Syncs, Visitor, VmRef, WaitSyncs, Walk,
};
use ftlproxy_wire::segment;
use ftlproxy_wire::session::{QueueId, SessionVm, VmId};
use ftlproxy_wire::{Buffer, Errno};
use zerocopy::{FromBytes, FromZeros, IntoBytes};

use crate::file::{File, VmMap};
use crate::{Facts, UserMemory};

use self::syncs::{CheckEntry, RecordSyncs, WorkSyncs};
pub use self::unmarshal::Unmarshal;

mod new_object_facts;
mod syncs;
mod unmarshal;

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
    in_segment: bool,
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
enum WorkSync<T> {
    Run,
    Send,
    Wait(T),
}

type WaitOnQueue<T> = fn(queue: u32, point: u64) -> T;

/// What a call asks of the guest besides the bytes that it sends, which [`crate::forward`] does
/// once the walk ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Intents {
    /// The object that the call creates.
    pub new_object: Option<NewObject>,
    /// The VM or the queue that the call creates.
    pub new_vm_or_queue: Option<VmOrQueue>,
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
    pub(crate) work: Option<SubmittedWork>,
    /// The queue that the call destroys.
    pub closed_queue: Option<QueueId>,
    /// The VM that the call destroys.
    pub closed_vm: Option<VmId>,
}

impl Intents {
    pub(crate) fn binds_on_default_queue(&self) -> bool {
        self.work.and_then(SubmittedWork::syncobj_bind_queue) == Some(BindQueue::Default)
    }
}

/// A VM or a queue that a call creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmOrQueue {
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
            in_segment: false,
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
        let outside = core::mem::replace(&mut self.in_segment, true);
        let marshalled = (0..count as usize).try_for_each(|index| {
            let at = element_addr(self.memory, index)?;
            let mut s = W::Struct::new_zeroed();
            self.memory
                .read(at, s.as_mut_bytes())
                .map_err(|_| Errno::EFAULT)?;
            self.inline::<W>(&mut s)?;
            let offset = start + index * size;
            let target = self.segments.get_mut(offset..).ok_or(Errno::EIO)?;
            s.write_to_prefix(target).map_err(|_| Errno::EIO)?;
            Ok(())
        });
        self.in_segment = outside;
        marshalled
    }

    fn links<L: Link>(&mut self, mut next: u64) -> Result<B, Errno> {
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
        Ok(links)
    }

    fn record_work(&mut self, work: SubmittedWork) {
        let intents = &mut self.intents;
        intents.work = Some(work);
        intents.changes |= WorkKind::of(work).signals_timeline();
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
        wait_on_queue: Option<WaitOnQueue<S::Struct>>,
    ) -> Result<WorkSync<S::Struct>, Errno> {
        let mut syncs = WorkSyncs {
            file: &mut *self.file,
            memory: &mut *self.memory,
            user_fence: &mut self.intents.user_fence,
            kind,
            wait_on_queue,
            sync: WorkSync::Run,
            signals: false,
        };
        S::walk(entry, &mut syncs)?;
        self.intents.signals_point |= syncs.signals;
        Ok(syncs.sync)
    }

    fn check_syncs<'s, S: Syncs>(
        &mut self,
        SyncArray { ptr, count }: SyncArray<'s>,
        work: SubmittedWork,
        max_sent: Option<u32>,
    ) -> Result<CheckedSyncs<'s, B>, Errno> {
        let kind = WorkKind::of(work);
        let addr = core::mem::take(ptr);
        let entries = core::mem::take(count);
        if let Pass::Lengths = self.pass {
            return Ok(CheckedSyncs {
                count,
                entries: B::default(),
                wait_budget: max_sent,
            });
        }
        let size = size_of::<S::Struct>() as u64;
        let mut checked = B::default();
        let mut sends = 0u32;
        for index in 0..u64::from(entries) {
            let mut entry = S::Struct::new_zeroed();
            let at = addr.checked_add(index * size).ok_or(Errno::EFAULT)?;
            self.memory
                .read(at, entry.as_mut_bytes())
                .map_err(|_| Errno::EFAULT)?;
            if let Err(rule) = S::check(&entry, work) {
                self.deny(rule)?;
            }
            let mut entry_check = CheckEntry::default();
            S::walk(&mut entry, &mut entry_check)?;
            if kind == WorkKind::Exec {
                sends = sends.checked_add(entry_check.sends).ok_or(Errno::EINVAL)?;
            }
            checked
                .append(entry.as_bytes())
                .map_err(|_| Errno::ENOMEM)?;
        }
        let wait_budget = max_sent
            .map(|max| max.checked_sub(sends).ok_or(Errno::EINVAL))
            .transpose()?;
        Ok(CheckedSyncs {
            count,
            entries: checked,
            wait_budget,
        })
    }

    fn send_syncs<S: Syncs>(
        &mut self,
        CheckedSyncs {
            count,
            mut entries,
            wait_budget,
        }: CheckedSyncs<'_, B>,
        work: SubmittedWork,
        wait_on_queue: Option<WaitOnQueue<S::Struct>>,
    ) -> Result<(), Errno> {
        let kind = WorkKind::of(work);
        let size = size_of::<S::Struct>();
        let mut sent = 0usize;
        let mut forwarded_waits = 0u32;
        let total = entries.len().checked_div(size).unwrap_or(0);
        for index in 0..total {
            let chunk = &entries[index * size..][..size];
            let mut entry = S::Struct::read_from_bytes(chunk).map_err(|_| Errno::EIO)?;
            let budget_left = wait_budget.is_none_or(|budget| forwarded_waits < budget);
            let sync =
                self.work_sync::<S>(&mut entry, kind, wait_on_queue.filter(|_| budget_left))?;
            let host = match sync {
                WorkSync::Run => continue,
                WorkSync::Send => entry,
                WorkSync::Wait(host) => {
                    forwarded_waits += 1;
                    host
                }
            };
            entries[sent * size..][..size].copy_from_slice(host.as_bytes());
            sent += 1;
        }
        *count = u32::try_from(sent).map_err(|_| Errno::EINVAL)?;
        if sent != 0 {
            segment::append(self.segments, &entries[..sent * size]).map_err(|_| Errno::ENOMEM)?;
        }
        Ok(())
    }
}

struct CheckedSyncs<'a, B> {
    count: &'a mut u32,
    entries: B,
    wait_budget: Option<u32>,
}

fn max_sent_beside_host_signal<S: SignalSyncs>() -> Result<Option<u32>, Errno> {
    S::MAX_ENTRIES
        .map(|max| max.checked_sub(1).ok_or(Errno::EINVAL))
        .transpose()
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

    fn optional_blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), Errno> {
        let given = *ptr != 0;
        self.blob(ptr, if given { len } else { 0 }, dir)?;
        *ptr = u64::from(given);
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
        let first = core::mem::take(ptr);
        let outside = core::mem::replace(&mut self.in_segment, true);
        let links = self.links::<L>(first);
        self.in_segment = outside;
        segment::append(self.segments, &links?).map_err(|_| Errno::ENOMEM)
    }

    fn object_fact(&mut self, _: &mut u64, _: FactObject, _: ObjectFact) -> Result<(), Errno> {
        if self.in_segment {
            Err(Errno::EIO)
        } else {
            Ok(())
        }
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        entries: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        self.record_work(work);
        let max_sent = max_sent_beside_host_signal::<S>()?;
        let checked = self.check_syncs::<S>(entries, work, max_sent)?;
        self.send_syncs::<S>(checked, work, Some(S::wait_on_queue))
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        self.record_work(work);
        let waits = self.check_syncs::<W>(waits, work, W::MAX_ENTRIES)?;
        let max_sent = max_sent_beside_host_signal::<S>()?;
        let signals = self.check_syncs::<S>(signals, work, max_sent)?;
        self.send_syncs::<W>(waits, work, Some(W::wait_on_queue))?;
        self.send_syncs::<S>(signals, work, None)
    }

    fn record_list<R: RecordList>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        self.record_work(work);
        let exec = matches!(work, SubmittedWork::Exec { .. });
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
                in_segment: true,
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
                let new = NewObject {
                    size,
                    residence,
                    export_refused,
                };
                let intents = &mut self.intents;
                if intents.new_object.replace(new).is_some() {
                    return Err(Errno::EIO);
                }
                intents.changes = true;
            }
            Name::Object => *field = self.file.object(*field)?.get(),
            Name::ClosedObject => return Err(Errno::EINVAL),
            Name::Vm { unknown } => {
                self.intents.vm = Some(SessionVm::Created(VmId::new(*field).ok_or(unknown)?));
            }
            Name::NewVm { .. } => {
                let intents = &mut self.intents;
                if intents.new_vm_or_queue.replace(VmOrQueue::Vm).is_some() {
                    return Err(Errno::EIO);
                }
                intents.changes = true;
                intents.records = true;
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
                if intents.new_vm_or_queue.replace(VmOrQueue::Queue).is_some() {
                    return Err(Errno::EIO);
                }
                intents.changes = true;
            }
            Name::ClosedQueue { .. } => {
                let intents = &mut self.intents;
                intents.changes = true;
                intents.closed_queue = QueueId::new(*field);
            }
            Name::VmAttributes { .. } | Name::Queue { .. } | Name::Gpu { .. } => {}
            Name::CharacterFile => {
                *field = self
                    .file
                    .character_file(*field)?
                    .map_or(NO_FILE, |session| session.0);
            }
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
