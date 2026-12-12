// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec::Vec;

use zerocopy::FromBytes;

use super::{Dir, Field, Link, Name, RecordList, Rule, SubmittedWork, Syncs, Visitor, Walk};

#[derive(Debug, PartialEq)]
pub(crate) enum Seen {
    Scalar(u64),
    Deadline(u64),
    Blob(u64, u32, Dir),
    Reserved,
    Named(u32, Name),
    FileVm,
}

#[derive(Default)]
pub(crate) struct Recorder(pub Vec<Seen>);

impl Visitor for Recorder {
    type Error = ();

    fn scalar<T: Field>(&mut self, field: &mut T) -> Result<(), ()> {
        let value = u32::read_from_bytes(field.as_bytes()).unwrap();
        self.0.push(Seen::Scalar(value.into()));
        Ok(())
    }

    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), ()> {
        self.0.push(Seen::Deadline(*timeout_ns));
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        unreachable!("the walks of the tests have no such field")
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        self.0.push(Seen::Reserved);
        Ok(())
    }

    fn blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), ()> {
        self.0.push(Seen::Blob(*ptr, len, dir));
        *ptr = 0;
        Ok(())
    }

    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), ()> {
        unreachable!("the walks of the tests have no array")
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), ()> {
        unreachable!("the walks of the tests have no pointers")
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), ()> {
        unreachable!("the walks of the tests have no chain")
    }

    fn syncs<S: Syncs>(&mut self, _: &mut u64, _: &mut u32, _: SubmittedWork) -> Result<(), ()> {
        unreachable!("the walks of the tests have no syncs")
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!("the walks of the tests have no record list")
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), ()> {
        self.0.push(Seen::Named(*field, name));
        Ok(())
    }

    fn file_vm(&mut self) -> Result<(), ()> {
        self.0.push(Seen::FileVm);
        Ok(())
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), ()> {
        unreachable!("the walks of the tests break no rule")
    }
}
