// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use core::num::{NonZeroU32, NonZeroU64};
use std::vec::Vec;

use ftlproxy_core::walk::{
    Binding, BoundObject, CallerSpan, Dir, Feature, Field, Link, MemoryObject, Name, Queue,
    RecordList, Report, Rule, SignalSyncs, SubmittedWork, SyncArray, SyncUse, Visitor, WaitSyncs,
    Walk,
};
use ftlproxy_wire::Errno;

use crate::{Refusal, Use};

mod exec;
mod forwarded;
mod gem;
mod pages;
mod query;
mod registry;
mod rewrite;
mod sync;
mod vm;
mod wait;

#[derive(Debug, PartialEq)]
pub(crate) enum Seen {
    MustBeZero,
    Scalar,
    Blob(u32),
    Reported(u32),
    Reserved,
    Denied(Option<Refusal>),
    Array(u32),
    Chain,
    Syncs(u32, SubmittedWork),
    Syncobj(u32, Option<u64>, SyncUse),
    UserFence(u64, u64),
    Names(Name),
    Binds(u32, Binding),
    BindsMemory(NonZeroU32, Binding),
    MemoryObject(CallerSpan),
    Replaced(Vec<u8>),
    Uses(Option<Use>),
}

const PAGE: NonZeroU64 = NonZeroU64::new(0x1000).unwrap();

#[derive(Default)]
struct Recorder {
    seen: Vec<Seen>,
    queue: Option<Queue>,
    memory: Option<MemoryObject>,
}

impl Visitor for Recorder {
    type Error = ();

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), ()> {
        self.seen.push(Seen::Scalar);
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        self.seen.push(Seen::MustBeZero);
        Ok(())
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        self.seen.push(Seen::Reserved);
        Ok(())
    }

    fn blob(&mut self, _: &mut u64, len: u32, _: Dir) -> Result<(), ()> {
        self.seen.push(Seen::Blob(len));
        Ok(())
    }

    fn reported_out(&mut self, _: &mut u64, len: &mut u32, _: Report) -> Result<(), ()> {
        self.seen.push(Seen::Reported(*len));
        Ok(())
    }

    fn array<W: Walk>(&mut self, _: &mut u64, count: u32, _: Dir) -> Result<(), ()> {
        self.seen.push(Seen::Array(count));
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), ()> {
        unreachable!("the walks of the tests have no pointer arrays")
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), ()> {
        self.seen.push(Seen::Chain);
        Ok(())
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        SyncArray { count, .. }: SyncArray<'_>,
        at: SubmittedWork,
    ) -> Result<(), ()> {
        self.seen.push(Seen::Syncs(*count, at));
        Ok(())
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!("xe submissions have one array of sync entries")
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!("the walks of the tests have no record lists")
    }

    fn syncobj(
        &mut self,
        handle: &mut u32,
        point: Option<&mut u64>,
        sync_use: SyncUse,
    ) -> Result<(), ()> {
        self.seen
            .push(Seen::Syncobj(*handle, point.map(|point| *point), sync_use));
        Ok(())
    }

    fn user_fence(&mut self, addr: &mut u64, value: &mut u64) -> Result<(), ()> {
        self.seen.push(Seen::UserFence(*addr, *value));
        Ok(())
    }

    fn names(&mut self, _: &mut u32, name: Name) -> Result<(), ()> {
        self.seen.push(Seen::Names(name));
        Ok(())
    }

    fn queue(&mut self, _: u32, _: Errno) -> Result<Option<Queue>, ()> {
        Ok(self.queue)
    }

    fn binds(&mut self, object: BoundObject<'_>, binding: Binding) -> Result<(), ()> {
        self.seen.push(match object {
            BoundObject::Handle(handle) => Seen::Binds(*handle, binding),
            BoundObject::Memory(object) => Seen::BindsMemory(object, binding),
        });
        Ok(())
    }

    fn memory_object(&mut self, memory: CallerSpan) -> Result<Option<MemoryObject>, ()> {
        self.seen.push(Seen::MemoryObject(memory));
        Ok(self.memory)
    }

    fn replaced<T: Field>(&mut self, field: &T) -> Result<(), ()> {
        self.seen.push(Seen::Replaced(field.as_bytes().to_vec()));
        Ok(())
    }

    fn uses<F: Feature>(&mut self, used: F) -> Result<(), ()> {
        let used = (&used as &dyn Feature).downcast::<Use>().copied();
        self.seen.push(Seen::Uses(used));
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), ()> {
        self.seen.push(Seen::Denied(rule.downcast().copied()));
        Err(())
    }
}

pub(crate) fn walked<W: Walk>(mut s: W::Struct) -> Vec<Seen> {
    let mut recorder = Recorder::default();
    let _walked = W::walk(&mut s, &mut recorder);
    recorder.seen
}

pub(crate) fn refuses<W: Walk>(s: W::Struct, refusal: Refusal) -> bool {
    walked::<W>(s).last() == Some(&Seen::Denied(Some(refusal)))
}
