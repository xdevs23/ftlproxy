// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec::Vec;

use ftlproxy_core::EngineClass;
use ftlproxy_core::walk::{
    Binding, BoundObject, Completion, Dir, FactObject, Feature, Field, Link, Name, ObjectFact,
    Queue, RecordList, Registry, Rule, SignalSyncs, SubmittedWork, SyncArray, SyncUse, Visitor,
    VmRef, WaitSyncs, Walk, WalkError,
};
use ftlproxy_wire::Errno;
use zerocopy::IntoBytes;

use crate::{Nouveau, Refusal, Use};

mod channel;
mod exec;
mod gem;
mod nvif;
mod param;
mod registry;
mod sync;
mod vm;

#[derive(Debug, PartialEq)]
enum Seen {
    Scalar,
    Reserved,
    Array(u32, Dir),
    SplitSyncs {
        waits: u32,
        signals: u32,
        work: SubmittedWork,
    },
    Syncobj(u32, Option<u64>, SyncUse),
    Names(u32, Name),
    Binds(u32, Binding),
    Replaced(Vec<u8>),
    Uses(Use),
    Placement(EngineClass),
    FileVm,
    MutatesSession,
    ObjectFact(FactObject, ObjectFact),
    Payload(usize),
    Denied(Refusal),
}

#[derive(Default)]
struct Recorder {
    seen: Vec<Seen>,
    queue: Option<Queue>,
    vm_completion: Option<Completion>,
}

impl Visitor for Recorder {
    type Error = ();

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), ()> {
        self.seen.push(Seen::Scalar);
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        unreachable!("no nouveau field must be zero")
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        self.seen.push(Seen::Reserved);
        Ok(())
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), ()> {
        unreachable!("no nouveau walk has a blob")
    }

    fn array<W: Walk>(&mut self, _: &mut u64, count: u32, dir: Dir) -> Result<(), ()> {
        self.seen.push(Seen::Array(count, dir));
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), ()> {
        unreachable!("no nouveau walk has an array of pointers")
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), ()> {
        unreachable!("no nouveau walk has an extension chain")
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!("nouveau submissions have separate arrays of waits and signals")
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), ()> {
        self.seen.push(Seen::SplitSyncs {
            waits: *waits.count,
            signals: *signals.count,
            work,
        });
        Ok(())
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!("no nouveau walk has a record list")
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

    fn file_vm(&mut self) -> Result<(), ()> {
        self.seen.push(Seen::FileVm);
        Ok(())
    }

    fn completion(&mut self, _: VmRef, _: Errno) -> Result<Option<Completion>, ()> {
        Ok(self.vm_completion)
    }

    fn queue(&mut self, _: u32, _: Errno) -> Result<Option<Queue>, ()> {
        Ok(self.queue)
    }

    fn placement(&mut self, class: EngineClass) -> Result<(), ()> {
        self.seen.push(Seen::Placement(class));
        Ok(())
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), ()> {
        self.seen.push(Seen::Names(*field, name));
        Ok(())
    }

    fn object_fact(&mut self, _: &mut u64, object: FactObject, fact: ObjectFact) -> Result<(), ()> {
        self.seen.push(Seen::ObjectFact(object, fact));
        Ok(())
    }

    fn binds(&mut self, object: BoundObject<'_>, binding: Binding) -> Result<(), ()> {
        match object {
            BoundObject::Handle(handle) => self.seen.push(Seen::Binds(*handle, binding)),
            BoundObject::Memory(_) => unreachable!("no nouveau walk binds memory of the caller"),
        }
        Ok(())
    }

    fn replaced<T: Field>(&mut self, field: &T) -> Result<(), ()> {
        self.seen.push(Seen::Replaced(field.as_bytes().to_vec()));
        Ok(())
    }

    fn uses<F: Feature>(&mut self, used: F) -> Result<(), ()> {
        let used = (&used as &dyn Feature).downcast::<Use>().copied();
        self.seen.push(Seen::Uses(
            used.expect("a nouveau walk reports a nouveau use"),
        ));
        Ok(())
    }

    fn mutates_session(&mut self) {
        self.seen.push(Seen::MutatesSession);
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), ()> {
        let refusal = rule.downcast::<Refusal>().copied();
        self.seen.push(Seen::Denied(
            refusal.expect("a nouveau walk breaks a nouveau rule"),
        ));
        Err(())
    }

    fn payload(&mut self, payload: &mut [u8]) -> Result<(), ()> {
        self.seen.push(Seen::Payload(payload.len()));
        Ok(())
    }
}

/// What the walk of the registered ioctl `nr` sees in `args`, and how the walk ends.
fn walk_ioctl(nr: u32, args: &mut [u8]) -> (Vec<Seen>, Result<(), WalkError<()>>) {
    walk_ioctl_with(Recorder::default(), nr, args)
}

fn walk_ioctl_with(
    mut recorder: Recorder,
    nr: u32,
    args: &mut [u8],
) -> (Vec<Seen>, Result<(), WalkError<()>>) {
    let ioctl = Nouveau.ioctl::<Recorder>(nr).expect("a registered ioctl");
    let walked = ioctl.walk(args, &mut recorder);
    (recorder.seen, walked)
}

/// What the walk `W` sees in `s`, which it accepts.
fn walked<W: Walk>(s: W::Struct) -> Vec<Seen> {
    walked_by::<W>(Recorder::default(), s)
}

fn walked_by<W: Walk>(mut recorder: Recorder, mut s: W::Struct) -> Vec<Seen> {
    assert_eq!(W::walk(&mut s, &mut recorder), Ok(()));
    recorder.seen
}

/// The rule that the walk `W` finds broken in `s`, with its error number.
fn refusal<W: Walk>(mut s: W::Struct) -> (Refusal, Errno) {
    let mut recorder = Recorder::default();
    assert_eq!(W::walk(&mut s, &mut recorder), Err(()));
    match recorder.seen.pop() {
        Some(Seen::Denied(refusal)) => (refusal, refusal.errno()),
        seen => panic!("the walk stopped without a refusal, after {seen:?}"),
    }
}

fn bytes_of<T: IntoBytes + zerocopy::Immutable>(s: &T) -> Vec<u8> {
    s.as_bytes().to_vec()
}
