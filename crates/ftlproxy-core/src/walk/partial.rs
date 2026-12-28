// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use super::{
    Dir, Field, Link, Name, RecordList, Report, Rule, SignalSyncs, SubmittedWork, SyncArray,
    Visitor, WaitSyncs, Walk,
};

/// A visitor that handles only the names of a walk, the lengths that the callee reports and the
/// rules that the call breaks, and leaves every other field as it is. A name, a bind into the VM
/// of the file and a length do nothing unless the visitor overrides its member. Every
/// `PartialVisitor` is a [`Visitor`].
pub trait PartialVisitor: Sized {
    /// Why a walk stops.
    type Error;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn names(&mut self, _field: &mut u32, _name: Name) -> Result<(), Self::Error> {
        Ok(())
    }

    /// As [`Visitor::file_vm`].
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn file_vm(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// A field that the caller sets to zero, which [`Visitor::must_be_zero`] and
    /// [`Visitor::reserved`] give.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn zero_field<T: Field>(&mut self, _: &T) -> Result<(), Self::Error> {
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn reported_out(
        &mut self,
        _ptr: &mut u64,
        _len: &mut u32,
        _report: Report,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns for the rule.
    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Self::Error>;
}

impl<P: PartialVisitor> Visitor for P {
    type Error = P::Error;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), P::Error> {
        Ok(())
    }

    fn deadline(&mut self, _: &mut u64) -> Result<(), P::Error> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), P::Error> {
        PartialVisitor::zero_field(self, field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), P::Error> {
        PartialVisitor::zero_field(self, field)
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), P::Error> {
        Ok(())
    }

    fn reported_out(
        &mut self,
        ptr: &mut u64,
        len: &mut u32,
        report: Report,
    ) -> Result<(), P::Error> {
        PartialVisitor::reported_out(self, ptr, len, report)
    }

    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), P::Error> {
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), P::Error> {
        Ok(())
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), P::Error> {
        Ok(())
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), P::Error> {
        Ok(())
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), P::Error> {
        Ok(())
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), P::Error> {
        Ok(())
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), P::Error> {
        PartialVisitor::names(self, field, name)
    }

    fn file_vm(&mut self) -> Result<(), P::Error> {
        PartialVisitor::file_vm(self)
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), P::Error> {
        PartialVisitor::deny(self, rule)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec::Vec;

    use super::super::recorder::{Recorder, Seen};
    use super::*;

    struct BindIntoTheFileVm;

    impl Walk for BindIntoTheFileVm {
        type Struct = u32;

        fn walk<V: Visitor>(s: &mut u32, v: &mut V) -> Result<(), V::Error> {
            v.file_vm()?;
            v.names(s, Name::Object)
        }
    }

    #[derive(Default)]
    struct Partial(Vec<&'static str>);

    impl PartialVisitor for Partial {
        type Error = ();

        fn file_vm(&mut self) -> Result<(), ()> {
            self.0.push("file vm");
            Ok(())
        }

        fn names(&mut self, _: &mut u32, _: Name) -> Result<(), ()> {
            self.0.push("name");
            Ok(())
        }

        fn deny(&mut self, _: &'static dyn Rule) -> Result<(), ()> {
            Err(())
        }
    }

    #[test]
    fn a_walk_hands_its_bind_into_the_vm_of_the_file_to_the_visitor_in_order() {
        let mut recorder = Recorder::default();
        BindIntoTheFileVm::walk(&mut 5, &mut recorder).unwrap();
        assert_eq!(recorder.0, [Seen::FileVm, Seen::Named(5, Name::Object)]);
    }

    #[test]
    fn a_partial_visitor_gets_the_bind_into_the_vm_of_the_file() {
        let mut partial = Partial::default();
        BindIntoTheFileVm::walk(&mut 5, &mut partial).unwrap();
        assert_eq!(partial.0, ["file vm", "name"]);
    }
}
