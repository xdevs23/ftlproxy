// SPDX-License-Identifier: GPL-3.0-only

//! The walks of the argument structs of the stand-in driver.

use core::num::NonZeroU32;

use ftlproxy_core::walk::{
    Backing, Binding, BoundObject, CallerSpan, Dir, DriverQueueState, MemoryObject, Name,
    Residence, Rule, Signal, SubmittedWork, SyncUse, Syncs, Visitor, VmRef, Walk,
};
use ftlproxy_wire::Errno;

use crate::uapi::{
    GEM_CREATE_HOST, GEM_CREATE_VM_PRIVATE, GemCreate, QueueCreate, QueueDestroy, SYNC_SIGNAL,
    SYNC_USER_FENCE, Submit, SyncEntry, VA_OP_MAP, VA_OP_MAP_MEMORY, VA_OP_UNMAP, Va, VaOp,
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
    /// The point 0 of a timeline.
    TimelinePoint,
}

impl Rule for Refusal {}

pub(crate) struct GemCreateWalk;

impl Walk for GemCreateWalk {
    type Struct = GemCreate;

    fn walk<V: Visitor>(s: &mut GemCreate, v: &mut V) -> Result<(), V::Error> {
        if s.flags & !(GEM_CREATE_HOST | GEM_CREATE_VM_PRIVATE) != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        v.scalar(&mut s.size)?;
        v.scalar(&mut s.flags)?;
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
        v.names(&mut s.handle, new)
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

pub(crate) struct QueueDestroyWalk;

impl Walk for QueueDestroyWalk {
    type Struct = QueueDestroy;

    fn walk<V: Visitor>(s: &mut QueueDestroy, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.queue, Name::ClosedQueue)?;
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
        let queue = v.queue(s.queue)?;
        let submitted = SubmittedWork::Exec {
            queue: s.queue,
            completion: queue.map(|queue| queue.completion),
            writes_user_fences: Some(true),
        };
        v.names(&mut s.queue, Name::Queue)?;
        v.syncs::<SyncWalk>(&mut s.syncs, &mut s.num_syncs, submitted)?;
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
    fn signal(signal: Signal) -> SyncEntry {
        match signal {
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
        }
    }

    fn wait_on_queue(queue: u32, point: u64) -> SyncEntry {
        SyncEntry {
            handle: queue,
            flags: 0,
            point,
            addr: 0,
        }
    }

    fn check(_: &SyncEntry, _: SubmittedWork) -> Result<(), &'static dyn Rule> {
        Ok(())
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
}
