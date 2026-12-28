// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::num::NonZeroU64;

use ftlproxy_core::walk::{
    Binding, BoundObject, CallerSpan, DeviceFact, Dir, FactObject, Field, Link, MemoryObject, Name,
    ObjectFact, Queue, RecordList, Rule, SignalSyncs, SubmittedWork, SyncArray, Visitor, WaitSyncs,
    Walk, WalkError,
};
use ftlproxy_walk::{Counterpart, RestoreError, restore_sent_fields, walk_each, walk_each_record};
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{ObjectId, QueueId, SessionVm, VmId};
use zerocopy::FromBytes;

use super::new_object_facts::NewObjectFacts;
use crate::UserMemory;
use crate::file::{File, VmMap};

/// Walks the caller's own arguments against the result of the call: writes the returned bytes
/// into the caller's memory at the caller's pointers, and makes the returned struct the result,
/// with the caller's values put back into the pointers, the handles of objects and the fields that
/// must be 0, and into the names in the arrays that the call returns. A call that succeeded also
/// takes effect in the guest: its VMs and their binding records follow what it did on the host.
/// Once the walk ends, the facts about its new object are written, the object gets a handle and
/// its new queue is added, in this order, so that a step that fails leaves no queue that the
/// caller cannot name.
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
    new_object_facts: NewObjectFacts,
    new_queue: Option<(QueueId, Queue)>,
    struct_len: Option<usize>,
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
            new_object_facts: NewObjectFacts::default(),
            new_queue: None,
            struct_len: None,
        }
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

    /// The bytes that the callee wrote to a buffer of `len` bytes, if it writes the buffer and the
    /// call succeeded.
    fn returned_segment(&mut self, len: u32, dir: Dir) -> Result<Option<&'a mut [u8]>, Errno> {
        let Some(segments) = self.segments.as_mut() else {
            return Ok(None);
        };
        if len == 0 || !dir.returns() {
            return Ok(None);
        }
        let bytes = segments.next().ok_or(Errno::EIO)?.map_err(|_| Errno::EIO)?;
        if bytes.len() != len as usize {
            return Err(Errno::EIO);
        }
        Ok(Some(bytes))
    }

    fn write_back(&mut self, addr: u64, len: u32, dir: Dir) -> Result<(), Errno> {
        match self.returned_segment(len, dir)? {
            Some(bytes) => self.memory.write(addr, bytes).map_err(|_| Errno::EFAULT),
            None => Ok(()),
        }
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

    fn keep_syncs(&mut self, SyncArray { ptr, count }: SyncArray<'_>) -> Result<(), Errno> {
        if self.sent_value(count)? != 0 {
            self.skip_sent()?;
        }
        self.keep(ptr)?;
        self.keep(count)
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
        for (fact, at) in core::mem::take(&mut self.new_object_facts).deferred() {
            let value = self.file.object_fact(FactObject::New, fact)?;
            self.returned_args.set(at, &value).ok_or(Errno::EIO)?;
        }
        if let Some(at) = self.new_handle {
            let handle = self.file.handle()?;
            self.returned_args.set(at, &handle).ok_or(Errno::EIO)?;
        }
        if let Some((id, queue)) = self.new_queue.take() {
            self.file.add_queue(id, queue)?;
        }
        let struct_len = size_of::<W::Struct>();
        let returned = self.returned_args.bytes().get(..struct_len);
        *s = W::Struct::read_from_bytes(returned.ok_or(Errno::EIO)?).map_err(|_| Errno::EIO)?;
        self.struct_len = Some(struct_len);
        Ok(())
    }

    fn payload(&mut self, payload: &mut [u8]) -> Result<(), Errno> {
        let start = self.struct_len.ok_or(Errno::EIO)?;
        let returned = self.returned_args.bytes().get(start..).ok_or(Errno::EIO)?;
        if returned.len() != payload.len() {
            return Err(Errno::EIO);
        }
        payload.copy_from_slice(returned);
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
        let Some(returned) = self.returned_segment(len, dir)? else {
            return Ok(());
        };
        if dir.sends() {
            let (memory, addr) = (&mut *self.memory, *ptr);
            restore_sent_fields::<W>(returned, |offset| caller_value(memory, addr, offset))
                .map_err(|error| match error {
                    WalkError::Visitor(RestoreError::OriginalMissing) => Errno::EFAULT,
                    _ => Errno::EIO,
                })?;
        }
        self.memory.write(*ptr, returned).map_err(|_| Errno::EFAULT)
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

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        entries: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.keep_syncs(entries)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.keep_syncs(waits)?;
        self.keep_syncs(signals)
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
            Name::Object | Name::CharacterFile => self.keep(field),
            Name::Vm { .. } => {
                self.vm = VmId::new(*field).map(SessionVm::Created);
                Ok(())
            }
            Name::NewVm { completion } if succeeded => {
                let vm = VmId::new(self.returned_value(field)?).ok_or(Errno::EIO)?;
                let inserted = self
                    .file
                    .vms(|vms| vms.insert(SessionVm::Created(vm), completion));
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
                match self.new_queue.replace((id, queue)) {
                    None => Ok(()),
                    Some(_) => Err(Errno::EIO),
                }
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

    fn object_fact(
        &mut self,
        field: &mut u64,
        object: FactObject,
        fact: ObjectFact,
    ) -> Result<(), Errno> {
        if !self.succeeded() {
            return self.keep(field);
        }
        let at = self.returned_args.offset(field).ok_or(Errno::EIO)?;
        if object == FactObject::New {
            return self.new_object_facts.defer(fact, at);
        }
        let value = self.file.object_fact(object, fact)?;
        self.returned_args.set(at, &value).ok_or(Errno::EIO)
    }

    fn device_fact(&mut self, field: &mut u32, fact: DeviceFact) -> Result<(), Errno> {
        if !self.succeeded() {
            return self.keep(field);
        }
        let at = self.returned_args.offset(field).ok_or(Errno::EIO)?;
        let value = self.file.device_fact(fact)?;
        self.returned_args.set(at, &value).ok_or(Errno::EIO)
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

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EIO)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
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

    fn object_fact(&mut self, _: &mut u64, _: FactObject, _: ObjectFact) -> Result<(), Errno> {
        Err(Errno::EIO)
    }

    fn device_fact(&mut self, _: &mut u32, _: DeviceFact) -> Result<(), Errno> {
        Err(Errno::EIO)
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Errno> {
        Err(Errno::EIO)
    }
}

/// The value that the caller has at `offset` in its array at `addr`.
fn caller_value<M: UserMemory>(memory: &mut M, addr: u64, offset: usize) -> Option<u32> {
    let at = addr.checked_add(u64::try_from(offset).ok()?)?;
    let mut value = [0; size_of::<u32>()];
    memory.read(at, &mut value).ok()?;
    Some(u32::from_ne_bytes(value))
}
