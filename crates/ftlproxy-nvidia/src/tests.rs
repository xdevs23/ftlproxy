// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec::Vec;

use ftlproxy_core::walk::{
    Binding, BoundObject, DeviceFact, Dir, FactObject, Feature, Field, Link, Name, ObjectFact,
    RecordList, Registry, Rule, SignalSyncs, SubmittedWork, SyncArray, SyncUse, Visitor, WaitSyncs,
    Walk, WalkError,
};
use ftlproxy_wire::Errno;

use crate::Refusal;

mod escape;
mod registry;
mod render;
mod rm;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Seen {
    Scalar,
    Reserved,
    Blob(u64, u32, Dir),
    Array(u64, u32, Dir),
    Zero,
    DeviceFact(DeviceFact),
    Named(Name),
    Payload(usize),
    Denied(Refusal),
}

/// What the recorder writes into a field that names something, as the guest writes the session of
/// a file into it.
const NAMED: u32 = 9;

#[derive(Default)]
struct Recorder {
    seen: Vec<Seen>,
    mutates: bool,
}

impl Visitor for Recorder {
    type Error = ();

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), ()> {
        self.seen.push(Seen::Scalar);
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        self.seen.push(Seen::Zero);
        Ok(())
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        self.seen.push(Seen::Reserved);
        Ok(())
    }

    fn blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), ()> {
        self.seen.push(Seen::Blob(*ptr, len, dir));
        Ok(())
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), ()> {
        self.seen.push(Seen::Array(*ptr, count, dir));
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), ()> {
        unreachable!("no nvidia walk has an array of pointers")
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), ()> {
        unreachable!("no nvidia walk has an extension chain")
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!("no nvidia walk submits work")
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!("no nvidia walk submits work")
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!("no nvidia walk has a record list")
    }

    fn syncobj(&mut self, _: &mut u32, _: Option<&mut u64>, _: SyncUse) -> Result<(), ()> {
        unreachable!("no nvidia walk has a syncobj")
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), ()> {
        *field = NAMED;
        self.seen.push(Seen::Named(name));
        Ok(())
    }

    fn object_fact(&mut self, _: &mut u64, _: FactObject, _: ObjectFact) -> Result<(), ()> {
        unreachable!("no nvidia walk reports a fact of an object")
    }

    fn device_fact(&mut self, _: &mut u32, fact: DeviceFact) -> Result<(), ()> {
        self.seen.push(Seen::DeviceFact(fact));
        Ok(())
    }

    fn binds(&mut self, _: BoundObject<'_>, _: Binding) -> Result<(), ()> {
        unreachable!("no nvidia walk binds an object")
    }

    fn uses<F: Feature>(&mut self, _: F) -> Result<(), ()> {
        unreachable!("no nvidia walk reports a use")
    }

    fn mutates_session(&mut self) {
        self.mutates = true;
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), ()> {
        let refusal = rule.downcast::<Refusal>().copied();
        self.seen.push(Seen::Denied(
            refusal.expect("an nvidia walk breaks an nvidia rule"),
        ));
        Err(())
    }

    fn payload(&mut self, payload: &mut [u8]) -> Result<(), ()> {
        self.seen.push(Seen::Payload(payload.len()));
        Ok(())
    }
}

/// What the walk of the ioctl `nr` of `registry` sees in `args`, and how the walk ends.
fn walk_ioctl<R: Registry>(
    registry: &R,
    nr: u32,
    args: &mut [u8],
) -> (Vec<Seen>, Result<(), WalkError<()>>) {
    let mut recorder = Recorder::default();
    let ioctl = registry.ioctl::<Recorder>(nr).expect("a registered ioctl");
    let walked = ioctl.walk(args, &mut recorder);
    (recorder.seen, walked)
}

/// What the walk `W` sees in `s`, which it accepts.
fn walked<W: Walk>(mut s: W::Struct) -> Vec<Seen> {
    let mut recorder = Recorder::default();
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
