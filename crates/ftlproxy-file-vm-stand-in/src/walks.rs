// SPDX-License-Identifier: GPL-3.0-only

//! The walks of the argument structs of the stand-in driver.

use core::num::NonZeroU32;

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use ftlproxy_core::walk::{
    Backing, Binding, BoundObject, CallerSpan, Dir, DriverQueueState, FactObject, MemoryObject,
    Name, ObjectFact, PayloadWalk, RecordList, Residence, Rule, Signal, SignalSyncs, SubmittedWork,
    SyncArray, SyncUse, Syncs, Visitor, VmRef, WaitSyncs, Walk,
};
use ftlproxy_wire::Errno;

use crate::uapi::{
    AsyncVa, BatchInfo, GEM_CREATE_HOST, GEM_CREATE_VM_PRIVATE, GemCreate, GemInfo,
    MESSAGE_REVERSE, Message, PointerGroup, PointerItem, PointerTree, QUEUE_OBJECT_SIZE,
    QueueCreate, QueueDestroy, QueueWithObjectCreate, RECORD_KIND_BATCH, RECORD_KIND_SIGNAL,
    RECORD_KIND_WAIT, RecordSubmit, RecordSubmitIn, RecordSubmitOut, SYNC_SIGNAL, SYNC_USER_FENCE,
    SplitSubmit, Submit, SubmitRecord, SyncEntry, SyncPoint, UnionOp, UnionOpIn, UnionOpOut,
    VA_OP_MAP, VA_OP_MAP_MEMORY, VA_OP_UNMAP, Va, VaOp,
};

/// Why the stand-in driver refuses a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A flag that the driver does not know.
    UnknownFlag,
    /// An operation that the driver does not know.
    UnknownOperation,
    /// A wait for a user fence, which only signals.
    UserFenceWait,
    UserFenceSignal,
    /// The point 0 of a timeline.
    TimelinePoint,
    /// A record kind that the driver does not know.
    UnknownRecord,
    UnknownMessage,
}

impl Rule for Refusal {}

pub(crate) struct GemCreateWalk;

impl Walk for GemCreateWalk {
    type Struct = GemCreate;

    fn walk<V: Visitor>(s: &mut GemCreate, v: &mut V) -> Result<(), V::Error> {
        if s.flags & !(GEM_CREATE_HOST | GEM_CREATE_VM_PRIVATE) != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        let residence = if s.flags & GEM_CREATE_HOST == 0 {
            Residence::GuestRam
        } else {
            Residence::Host
        };
        let private = s.flags & GEM_CREATE_VM_PRIVATE != 0;
        let new = Name::NewObject {
            size: s.size,
            residence,
            vm: private.then_some(VmRef::OfFile),
            unknown: Errno::ENOENT,
            export_refused: private.then_some(Errno::EPERM),
        };
        v.object_fact(&mut s.size, FactObject::New, ObjectFact::Size)?;
        v.scalar(&mut s.flags)?;
        v.names(&mut s.handle, new)?;
        v.object_fact(&mut s.map_offset, FactObject::New, ObjectFact::MmapOffset)
    }
}

pub(crate) struct GemInfoWalk;

impl Walk for GemInfoWalk {
    type Struct = GemInfo;

    fn walk<V: Visitor>(s: &mut GemInfo, v: &mut V) -> Result<(), V::Error> {
        let object = FactObject::Handle(s.handle);
        v.names(&mut s.handle, Name::Object)?;
        v.reserved(&s.pad)?;
        v.object_fact(&mut s.size, object, ObjectFact::Size)?;
        v.object_fact(&mut s.map_offset, object, ObjectFact::MmapOffset)
    }
}

pub(crate) struct QueueCreateWalk;

impl Walk for QueueCreateWalk {
    type Struct = QueueCreate;

    fn walk<V: Visitor>(s: &mut QueueCreate, v: &mut V) -> Result<(), V::Error> {
        let new = Name::NewQueue {
            vm: VmRef::OfFile,
            unknown: Errno::EINVAL,
            state: DriverQueueState::new(0),
        };
        v.names(&mut s.queue, new)?;
        v.reserved(&s.pad)
    }
}

pub(crate) struct QueueWithObjectCreateWalk;

impl Walk for QueueWithObjectCreateWalk {
    type Struct = QueueWithObjectCreate;

    fn walk<V: Visitor>(s: &mut QueueWithObjectCreate, v: &mut V) -> Result<(), V::Error> {
        let queue = Name::NewQueue {
            vm: VmRef::OfFile,
            unknown: Errno::EINVAL,
            state: DriverQueueState::new(0),
        };
        v.names(&mut s.queue, queue)?;
        let object = Name::NewObject {
            size: QUEUE_OBJECT_SIZE,
            residence: Residence::Host,
            vm: None,
            unknown: Errno::EINVAL,
            export_refused: None,
        };
        v.names(&mut s.object, object)
    }
}

pub(crate) struct QueueDestroyWalk;

impl Walk for QueueDestroyWalk {
    type Struct = QueueDestroy;

    fn walk<V: Visitor>(s: &mut QueueDestroy, v: &mut V) -> Result<(), V::Error> {
        v.names(
            &mut s.queue,
            Name::ClosedQueue {
                unknown: Errno::ENOENT,
            },
        )?;
        v.reserved(&s.pad)
    }
}

pub(crate) struct VaWalk;

impl Walk for VaWalk {
    type Struct = Va;

    fn walk<V: Visitor>(s: &mut Va, v: &mut V) -> Result<(), V::Error> {
        v.file_vm()?;
        v.array::<VaOpWalk>(&mut s.ops, s.num_ops, Dir::In)?;
        v.scalar(&mut s.num_ops)?;
        v.reserved(&s.pad)
    }
}

pub(crate) struct AsyncVaWalk;

impl Walk for AsyncVaWalk {
    type Struct = AsyncVa;

    fn walk<V: Visitor>(s: &mut AsyncVa, v: &mut V) -> Result<(), V::Error> {
        v.file_vm()?;
        let bind = SubmittedWork::Bind {
            queue: None,
            completion: v.completion(VmRef::OfFile, Errno::EINVAL)?,
            empty: s.num_ops == 0,
        };
        v.array::<VaOpWalk>(&mut s.ops, s.num_ops, Dir::In)?;
        v.scalar(&mut s.num_ops)?;
        let waits = SyncArray {
            ptr: &mut s.waits,
            count: &mut s.num_waits,
        };
        let signals = SyncArray {
            ptr: &mut s.signals,
            count: &mut s.num_signals,
        };
        v.split_syncs::<SyncPointWaitWalk, SyncPointSignalWalk>(waits, signals, bind)?;
        v.reserved(&s.pad)
    }
}

struct VaOpWalk;

impl Walk for VaOpWalk {
    type Struct = VaOp;

    fn walk<V: Visitor>(s: &mut VaOp, v: &mut V) -> Result<(), V::Error> {
        if !matches!(s.op, VA_OP_MAP | VA_OP_MAP_MEMORY | VA_OP_UNMAP) {
            return v.deny(&Refusal::UnknownOperation);
        }
        v.scalar(&mut s.offset)?;
        v.scalar(&mut s.addr)?;
        v.scalar(&mut s.range)?;
        let memory_object = if s.op == VA_OP_MAP_MEMORY {
            memory_object(s, v)?
        } else {
            None
        };
        v.scalar(&mut s.op)?;
        let binding = binding(s);
        match memory_object {
            Some(object) => v.binds(BoundObject::Memory(object), binding),
            None => v.binds(BoundObject::Handle(&mut s.handle), binding),
        }
    }
}

fn memory_object<V: Visitor>(s: &mut VaOp, v: &mut V) -> Result<Option<NonZeroU32>, V::Error> {
    v.must_be_zero(&s.handle)?;
    let memory = CallerSpan {
        addr: s.offset,
        len: s.range,
        writable: true,
    };
    let Some(MemoryObject { object, offset }) = v.memory_object(memory)? else {
        return Ok(None);
    };
    v.replaced(&s.op)?;
    v.replaced(&s.handle)?;
    v.replaced(&s.offset)?;
    (s.op, s.handle, s.offset) = (VA_OP_MAP, object.get(), offset);
    Ok(Some(object))
}

fn binding(s: &VaOp) -> Binding {
    let (addr, range) = (s.addr, s.range);
    let map = |backing| Binding::Map {
        addr,
        range,
        backing,
        writable: true,
    };
    match s.op {
        VA_OP_MAP => map(Backing::Object { offset: s.offset }),
        VA_OP_MAP_MEMORY => map(Backing::Memory { addr: s.offset }),
        _ => Binding::Unmap { addr, range },
    }
}

pub(crate) struct SubmitWalk;

impl Walk for SubmitWalk {
    type Struct = Submit;

    fn walk<V: Visitor>(s: &mut Submit, v: &mut V) -> Result<(), V::Error> {
        let queue = v.queue(s.queue, Errno::ENOENT)?;
        let submitted = SubmittedWork::Exec {
            queue: s.queue,
            completion: queue.map(|queue| queue.completion),
            writes_user_fences: Some(true),
        };
        v.names(
            &mut s.queue,
            Name::Queue {
                unknown: Errno::ENOENT,
            },
        )?;
        v.syncs::<SyncWalk>(
            SyncArray {
                ptr: &mut s.syncs,
                count: &mut s.num_syncs,
            },
            submitted,
        )?;
        v.scalar(&mut s.address)
    }
}

/// The walk of a [`SyncEntry`].
pub struct SyncWalk;

impl Walk for SyncWalk {
    type Struct = SyncEntry;

    fn walk<V: Visitor>(s: &mut SyncEntry, v: &mut V) -> Result<(), V::Error> {
        if s.flags & !(SYNC_SIGNAL | SYNC_USER_FENCE) != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        let sync_use = if s.flags & SYNC_SIGNAL == 0 {
            SyncUse::Wait
        } else {
            SyncUse::Signal
        };
        v.scalar(&mut s.flags)?;
        if s.flags & SYNC_USER_FENCE == 0 {
            if s.point == 0 {
                return v.deny(&Refusal::TimelinePoint);
            }
            v.syncobj(&mut s.handle, Some(&mut s.point), sync_use)?;
            return v.must_be_zero(&s.addr);
        }
        if sync_use == SyncUse::Wait {
            return v.deny(&Refusal::UserFenceWait);
        }
        v.must_be_zero(&s.handle)?;
        v.user_fence(&mut s.addr, &mut s.point)
    }
}

impl Syncs for SyncWalk {
    const MAX_ENTRIES: Option<u32> = None;

    fn check(_: &SyncEntry, _: SubmittedWork) -> Result<(), &'static dyn Rule> {
        Ok(())
    }
}

impl WaitSyncs for SyncWalk {
    fn wait_on_queue(queue: u32, point: u64) -> SyncEntry {
        SyncEntry {
            handle: queue,
            flags: 0,
            point,
            addr: 0,
        }
    }
}

impl SignalSyncs for SyncWalk {
    fn signal(signal: Signal) -> Result<SyncEntry, &'static dyn Rule> {
        Ok(match signal {
            Signal::Timeline { handle, point } => SyncEntry {
                handle,
                flags: SYNC_SIGNAL,
                point,
                addr: 0,
            },
            Signal::UserFence { addr, value } => SyncEntry {
                handle: 0,
                flags: SYNC_SIGNAL | SYNC_USER_FENCE,
                point: value,
                addr,
            },
        })
    }
}

struct UnionOpOutWalk;

impl Walk for UnionOpOutWalk {
    type Struct = UnionOpOut;

    fn walk<V: Visitor>(s: &mut UnionOpOut, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.result_id)?;
        v.scalar(&mut s.status)?;
        v.scalar(&mut s.sequence)
    }
}

pub(crate) struct UnionOpWalk;

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
struct UnionOpSplit {
    out: UnionOpOut,
    tail: [u64; 3],
}

impl Walk for UnionOpWalk {
    type Struct = UnionOp;

    fn walk<V: Visitor>(s: &mut UnionOp, v: &mut V) -> Result<(), V::Error> {
        let split: &mut UnionOpSplit = zerocopy::transmute_mut!(s);
        v.returned::<UnionOpOutWalk>(&mut split.out)?;
        let input: &mut UnionOpIn = zerocopy::transmute_mut!(s);
        v.names(&mut input.handle, Name::Object)?;
        v.must_be_zero(&input.must_be_zero)?;
        v.blob(&mut input.data_ptr, input.data_len, Dir::In)?;
        v.scalar(&mut input.data_len)?;
        v.names(&mut input.tail_handle, Name::Object)?;
        v.blob(&mut input.tail_ptr, input.tail_len, Dir::In)?;
        v.scalar(&mut input.tail_len)?;
        v.reserved(&input.pad)
    }
}

pub(crate) struct PointerTreeWalk;

impl Walk for PointerTreeWalk {
    type Struct = PointerTree;

    fn walk<V: Visitor>(s: &mut PointerTree, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.num_groups)?;
        v.scalar(&mut s.tail_len)?;
        v.pointers::<PointerGroupWalk>(&mut s.groups, s.num_groups)?;
        v.blob(&mut s.tail_blob, s.tail_len, Dir::In)
    }
}

struct PointerGroupWalk;

impl Walk for PointerGroupWalk {
    type Struct = PointerGroup;

    fn walk<V: Visitor>(s: &mut PointerGroup, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.handle, Name::Object)?;
        v.scalar(&mut s.num_items)?;
        v.array::<PointerItemWalk>(&mut s.items, s.num_items, Dir::In)
    }
}

struct PointerItemWalk;

impl Walk for PointerItemWalk {
    type Struct = PointerItem;

    fn walk<V: Visitor>(s: &mut PointerItem, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.tag)?;
        v.scalar(&mut s.data_len)?;
        v.blob(&mut s.data, s.data_len, Dir::In)
    }
}

struct RecordSubmitOutWalk;

impl Walk for RecordSubmitOutWalk {
    type Struct = RecordSubmitOut;

    fn walk<V: Visitor>(s: &mut RecordSubmitOut, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.seq)
    }
}

pub(crate) struct RecordSubmitWalk;

impl Walk for RecordSubmitWalk {
    type Struct = RecordSubmit;

    fn walk<V: Visitor>(s: &mut RecordSubmit, v: &mut V) -> Result<(), V::Error> {
        let out: &mut RecordSubmitOut = zerocopy::transmute_mut!(&mut s.bytes[0]);
        v.returned::<RecordSubmitOutWalk>(out)?;
        let input: &mut RecordSubmitIn = zerocopy::transmute_mut!(s);
        let queue = v.queue(input.queue, Errno::ENOENT)?;
        let submitted = SubmittedWork::Exec {
            queue: input.queue,
            completion: queue.map(|queue| queue.completion),
            writes_user_fences: Some(false),
        };
        v.names(
            &mut input.queue,
            Name::Queue {
                unknown: Errno::ENOENT,
            },
        )?;
        v.record_list::<SubmitRecords>(&mut input.records, &mut input.num_records, submitted)
    }
}

struct BatchInfoWalk;

impl Walk for BatchInfoWalk {
    type Struct = BatchInfo;

    fn walk<V: Visitor>(s: &mut BatchInfo, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.handle, Name::Object)?;
        v.reserved(&s.pad)?;
        v.scalar(&mut s.address)
    }
}

pub(crate) struct MessageWalk;

impl Walk for MessageWalk {
    type Struct = Message;

    fn walk<V: Visitor>(s: &mut Message, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.kind)?;
        v.reserved(&s.pad)
    }

    fn selector(s: &Message) -> Option<u32> {
        Some(s.kind)
    }
}

impl PayloadWalk for MessageWalk {
    fn check_payload(s: &Message, _: &[u8]) -> Result<(), &'static dyn Rule> {
        match s.kind {
            MESSAGE_REVERSE => Ok(()),
            _ => Err(&Refusal::UnknownMessage),
        }
    }
}

pub(crate) struct SplitSubmitWalk;

impl Walk for SplitSubmitWalk {
    type Struct = SplitSubmit;

    fn walk<V: Visitor>(s: &mut SplitSubmit, v: &mut V) -> Result<(), V::Error> {
        let queue = v.queue(s.queue, Errno::ENOENT)?;
        let submitted = SubmittedWork::Exec {
            queue: s.queue,
            completion: queue.map(|queue| queue.completion),
            writes_user_fences: Some(false),
        };
        v.names(
            &mut s.queue,
            Name::Queue {
                unknown: Errno::ENOENT,
            },
        )?;
        let waits = SyncArray {
            ptr: &mut s.waits,
            count: &mut s.num_waits,
        };
        let signals = SyncArray {
            ptr: &mut s.signals,
            count: &mut s.num_signals,
        };
        v.split_syncs::<SyncPointWaitWalk, SyncPointSignalWalk>(waits, signals, submitted)?;
        v.reserved(&s.pad)?;
        v.scalar(&mut s.address)
    }
}

fn wait_on_queue_entry(queue: u32, point: u64) -> SyncPoint {
    SyncPoint {
        handle: queue,
        pad: 0,
        point,
    }
}

struct SyncPointWaitWalk;

impl Walk for SyncPointWaitWalk {
    type Struct = SyncPoint;

    fn walk<V: Visitor>(s: &mut SyncPoint, v: &mut V) -> Result<(), V::Error> {
        if s.point == 0 {
            return v.deny(&Refusal::TimelinePoint);
        }
        v.syncobj(&mut s.handle, Some(&mut s.point), SyncUse::Wait)?;
        v.reserved(&s.pad)
    }
}

impl Syncs for SyncPointWaitWalk {
    const MAX_ENTRIES: Option<u32> = None;

    fn check(_: &SyncPoint, _: SubmittedWork) -> Result<(), &'static dyn Rule> {
        Ok(())
    }
}

impl WaitSyncs for SyncPointWaitWalk {
    fn wait_on_queue(queue: u32, point: u64) -> SyncPoint {
        wait_on_queue_entry(queue, point)
    }
}

struct SyncPointSignalWalk;

impl Walk for SyncPointSignalWalk {
    type Struct = SyncPoint;

    fn walk<V: Visitor>(s: &mut SyncPoint, v: &mut V) -> Result<(), V::Error> {
        if s.point == 0 {
            return v.deny(&Refusal::TimelinePoint);
        }
        v.syncobj(&mut s.handle, Some(&mut s.point), SyncUse::Signal)?;
        v.reserved(&s.pad)
    }
}

impl Syncs for SyncPointSignalWalk {
    const MAX_ENTRIES: Option<u32> = None;

    fn check(_: &SyncPoint, _: SubmittedWork) -> Result<(), &'static dyn Rule> {
        Ok(())
    }
}

impl SignalSyncs for SyncPointSignalWalk {
    fn signal(signal: Signal) -> Result<SyncPoint, &'static dyn Rule> {
        let Signal::Timeline { handle, point } = signal else {
            return Err(&Refusal::UserFenceSignal);
        };
        Ok(SyncPoint {
            handle,
            pad: 0,
            point,
        })
    }
}

/// The record list of [`RecordSubmit`].
pub struct SubmitRecords;

impl RecordList for SubmitRecords {
    type Record = SubmitRecord;
    type WaitEntry = SyncPoint;
    type SignalEntry = SyncPoint;

    fn is_sync(record: &SubmitRecord) -> bool {
        matches!(record.kind, RECORD_KIND_WAIT | RECORD_KIND_SIGNAL)
    }

    fn walk_record<V: Visitor>(
        record: &mut SubmitRecord,
        v: &mut V,
        _: SubmittedWork,
    ) -> Result<(), V::Error> {
        v.scalar(&mut record.kind)?;
        v.scalar(&mut record.count)?;
        match record.kind {
            RECORD_KIND_BATCH => {
                v.array::<BatchInfoWalk>(&mut record.payload, record.count, Dir::In)
            }
            RECORD_KIND_WAIT => {
                v.array::<SyncPointWaitWalk>(&mut record.payload, record.count, Dir::In)
            }
            RECORD_KIND_SIGNAL => {
                v.array::<SyncPointSignalWalk>(&mut record.payload, record.count, Dir::In)
            }
            _ => v.deny(&Refusal::UnknownRecord),
        }
    }

    fn payload_ptr(record: &mut SubmitRecord) -> &mut u64 {
        &mut record.payload
    }

    fn wait_record(count: u32) -> SubmitRecord {
        SubmitRecord {
            kind: RECORD_KIND_WAIT,
            count,
            payload: 0,
        }
    }

    fn wait_entry(queue: u32, point: u64) -> SyncPoint {
        wait_on_queue_entry(queue, point)
    }

    fn signal_record(signal: Signal) -> (SubmitRecord, SyncPoint) {
        let (handle, point) = match signal {
            Signal::Timeline { handle, point } => (handle, point),
            Signal::UserFence { value, .. } => (0, value),
        };
        (
            SubmitRecord {
                kind: RECORD_KIND_SIGNAL,
                count: 1,
                payload: 0,
            },
            SyncPoint {
                handle,
                pad: 0,
                point,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use ftlproxy_core::walk::PartialVisitor;

    use super::*;

    #[derive(Default)]
    struct RecordedNames(Vec<Name>);

    impl PartialVisitor for RecordedNames {
        type Error = &'static dyn Rule;

        fn names(&mut self, _: &mut u32, name: Name) -> Result<(), &'static dyn Rule> {
            self.0.push(name);
            Ok(())
        }

        fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), &'static dyn Rule> {
            Err(rule)
        }
    }

    fn named(flags: u32) -> Vec<Name> {
        let mut create = GemCreate {
            size: 4096,
            flags,
            handle: 0,
            map_offset: 0,
        };
        let mut recorded = RecordedNames::default();
        GemCreateWalk::walk(&mut create, &mut recorded).unwrap();
        recorded.0
    }

    #[test]
    fn a_private_object_belongs_to_the_vm_of_the_file_and_refuses_export() {
        let private = Name::NewObject {
            size: 4096,
            residence: Residence::GuestRam,
            vm: Some(VmRef::OfFile),
            unknown: Errno::ENOENT,
            export_refused: Some(Errno::EPERM),
        };
        assert_eq!(named(GEM_CREATE_VM_PRIVATE), [private]);

        let shared = Name::NewObject {
            size: 4096,
            residence: Residence::Host,
            vm: None,
            unknown: Errno::ENOENT,
            export_refused: None,
        };
        assert_eq!(named(GEM_CREATE_HOST), [shared]);
    }

    #[test]
    fn a_sync_point_signals_a_timeline_point_and_fails_for_a_user_fence() {
        let timeline = Signal::Timeline {
            handle: 6,
            point: 41,
        };
        let entry = SyncPoint {
            handle: 6,
            pad: 0,
            point: 41,
        };
        assert_eq!(SyncPointSignalWalk::signal(timeline).unwrap(), entry);

        let user_fence = Signal::UserFence {
            addr: 0x1000,
            value: 1,
        };
        let rule = SyncPointSignalWalk::signal(user_fence).unwrap_err();
        assert_eq!(rule.downcast(), Some(&Refusal::UserFenceSignal));
    }
}
