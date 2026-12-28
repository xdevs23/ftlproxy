// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_wire::Errno;

use crate::EngineClass;

use super::{
    Binding, BoundObject, CallerSpan, Completion, DeviceFact, Dir, FactObject, Feature, Field,
    LengthOverflow, Link, MemoryObject, Name, ObjectFact, Queue, RecordList, Report, Rule,
    SignalSyncs, SubmittedWork, SyncArray, SyncUse, VmRef, WaitSyncs, Walk,
};

/// The logic of one side, applied to every field a walk hands it.
pub trait Visitor: Sized {
    /// Why a walk stops.
    type Error;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn args<W: Walk>(&mut self, s: &mut W::Struct) -> Result<(), Self::Error> {
        W::walk(s, self)
    }

    /// Walks the output arm that the callee writes into the argument struct once the call succeeds,
    /// for a union argument struct where output bytes overlap input fields. A walk calls this before
    /// walking the input fields.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn returned<W: Walk>(&mut self, out: &mut W::Struct) -> Result<(), Self::Error> {
        W::walk(out, self)
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn scalar<T: Field>(&mut self, field: &mut T) -> Result<(), Self::Error>;

    /// An absolute `CLOCK_MONOTONIC` nanosecond deadline (`0` = poll, `u64::MAX` = infinite).
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), Self::Error> {
        self.scalar(timeout_ns)
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Self::Error>;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Self::Error>;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), Self::Error>;

    /// A [`Visitor::blob`] that the caller may leave out with a null pointer, which the callee then
    /// gets as well.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn optional_blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), Self::Error> {
        let len = if *ptr == 0 { 0 } else { len };
        self.blob(ptr, len, dir)
    }

    /// An output whose length the callee reports in `len`. The guest asks for the lengths in a call
    /// of their own first, so a walk that reports lengths submits no work.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn reported_out(
        &mut self,
        ptr: &mut u64,
        len: &mut u32,
        report: Report,
    ) -> Result<(), Self::Error> {
        match report.bytes_of(*len) {
            Some(bytes) => self.blob(ptr, bytes, Dir::Out),
            None => self.deny(&LengthOverflow),
        }
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Self::Error>;

    /// An input array of `count` user pointers, each pointing to one `W::Struct`.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn pointers<W: Walk>(&mut self, ptr: &mut u64, count: u32) -> Result<(), Self::Error>;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn chain<L: Link>(&mut self, ptr: &mut u64) -> Result<(), Self::Error>;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        entries: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Self::Error>;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Self::Error>;

    /// A submission whose arguments are an input pointer-array of tagged records.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn record_list<R: RecordList>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Self::Error>;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn syncobj(
        &mut self,
        handle: &mut u32,
        point: Option<&mut u64>,
        _sync_use: SyncUse,
    ) -> Result<(), Self::Error> {
        self.scalar(handle)?;
        point.map_or(Ok(()), |point| self.scalar(point))
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn user_fence(&mut self, addr: &mut u64, value: &mut u64) -> Result<(), Self::Error> {
        self.scalar(addr)?;
        self.scalar(value)
    }

    /// How the work of the VM `vm` completes, if the visitor tracks the VMs of the file.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns, such as `unknown` for a VM that the file
    /// lacks.
    fn completion(
        &mut self,
        _vm: VmRef,
        _unknown: Errno,
    ) -> Result<Option<Completion>, Self::Error> {
        Ok(None)
    }

    /// Makes known that the call binds into the implicit VM of the open DRM file, for a bind
    /// whose struct names no VM, in the place of a [`Name::Vm`].
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns, such as for a file without such a VM.
    fn file_vm(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// What the visitor tracks for the queue `queue`, if it tracks the queues of the file.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns, such as `unknown` for a queue that the file
    /// lacks.
    fn queue(&mut self, _queue: u32, _unknown: Errno) -> Result<Option<Queue>, Self::Error> {
        Ok(None)
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn placement(&mut self, _class: EngineClass) -> Result<(), Self::Error> {
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn names(&mut self, field: &mut u32, _name: Name) -> Result<(), Self::Error> {
        self.scalar(field)
    }

    /// A field into which the callee writes `fact` about `object`.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn object_fact(
        &mut self,
        field: &mut u64,
        _object: FactObject,
        _fact: ObjectFact,
    ) -> Result<(), Self::Error> {
        self.scalar(field)
    }

    /// A field into which the callee writes `fact` about the device.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn device_fact(&mut self, field: &mut u32, _fact: DeviceFact) -> Result<(), Self::Error> {
        self.scalar(field)
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn binds(&mut self, object: BoundObject<'_>, _binding: Binding) -> Result<(), Self::Error> {
        match object {
            BoundObject::Handle(handle) if *handle == 0 => self.scalar(handle),
            BoundObject::Handle(handle) => self.names(handle, Name::Object),
            BoundObject::Memory(_) => Ok(()),
        }
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn memory_object(&mut self, _memory: CallerSpan) -> Result<Option<MemoryObject>, Self::Error> {
        Ok(None)
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn replaced<T: Field>(&mut self, _field: &T) -> Result<(), Self::Error> {
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn uses<F: Feature>(&mut self, _used: F) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Records that the call mutates kernel session state even without creating/closing a tracked
    /// resource or submitting GPU work.
    fn mutates_session(&mut self) {}

    /// # Errors
    ///
    /// Fails with the error that the visitor returns for the rule.
    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Self::Error>;

    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn inline<W: Walk>(&mut self, s: &mut W::Struct) -> Result<(), Self::Error> {
        W::walk(s, self)
    }

    /// The payload that follows the argument struct in a call to a caller-sized ioctl, visited
    /// after the struct.
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn payload(&mut self, _payload: &mut [u8]) -> Result<(), Self::Error> {
        Ok(())
    }
}
