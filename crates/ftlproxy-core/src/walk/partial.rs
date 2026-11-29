// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use super::{Dir, Field, Link, Name, Report, Rule, SubmittedWork, Syncs, Visitor, Walk};

/// A visitor that handles only the names of a walk, the lengths that the callee reports and the
/// rules that the call breaks, and leaves every other field as it is. A name and a length do
/// nothing unless the visitor overrides its member. Every `PartialVisitor` is a [`Visitor`].
pub trait PartialVisitor: Sized {
    /// Why a walk stops.
    type Error;

    /// # Errors
    ///
    /// Fails with the error of the visitor.
    fn names(&mut self, _field: &mut u32, _name: Name) -> Result<(), Self::Error> {
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with the error of the visitor.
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
    /// Fails with the error of the visitor for the rule.
    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Self::Error>;
}

impl<P: PartialVisitor> Visitor for P {
    type Error = P::Error;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), P::Error> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), P::Error> {
        Ok(())
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), P::Error> {
        Ok(())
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

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), P::Error> {
        Ok(())
    }

    fn syncs<S: Syncs>(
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

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), P::Error> {
        PartialVisitor::deny(self, rule)
    }
}
