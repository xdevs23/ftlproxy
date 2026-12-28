// SPDX-License-Identifier: GPL-3.0-only

use std::vec;

use ftlproxy_core::walk::{
    Dir, Field, Link, Name, RecordList, Rule, SignalSyncs, SubmittedWork, SyncArray, Visitor,
    WaitSyncs, Walk,
};
use ftlproxy_walk::{Counterpart, restore_sent_fields};
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment;
use ftlproxy_wire::session::{ObjectId, VmId};
use zerocopy::FromBytes;

use super::Returning;
use super::rebuild::bytes_of;
use crate::{SessionState, queue_id};

pub(super) struct Collect<'a> {
    pub(super) returned_args: Counterpart<'a>,
    pub(super) returning: vec::IntoIter<Returning>,
    pub(super) segments: Option<&'a mut Vec<u8>>,
    pub(super) state: Option<&'a mut SessionState>,
}

impl Collect<'_> {
    fn push_returned(&mut self, len: u32, buffer: &[u8]) -> Result<(), Errno> {
        if let Some(list) = self.segments.as_deref_mut() {
            let returned = segment::push(list, len).map_err(|_| Errno::ENOMEM)?;
            returned.copy_from_slice(buffer);
        }
        Ok(())
    }

    fn copy_syncs(&mut self, SyncArray { ptr, count }: SyncArray<'_>) -> Result<(), Errno> {
        self.returned_args.copy(ptr).ok_or(Errno::EIO)?;
        self.returned_args.copy(count).ok_or(Errno::EIO)
    }
}

impl Visitor for Collect<'_> {
    type Error = Errno;

    fn args<W: Walk>(&mut self, s: &mut W::Struct) -> Result<(), Errno> {
        self.returned_args.place(s);
        W::walk(s, self)
    }

    fn returned<W: Walk>(&mut self, out: &mut W::Struct) -> Result<(), Errno> {
        W::walk(out, self)?;
        if self.segments.is_some() {
            self.returned_args.hold(out).ok_or(Errno::EIO)?;
        }
        Ok(())
    }

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), Errno> {
        self.returned_args.copy(timeout_ns).ok_or(Errno::EIO)
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), Errno> {
        Ok(())
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), Errno> {
        Ok(())
    }

    fn blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), Errno> {
        self.returned_args.copy(ptr).ok_or(Errno::EIO)?;
        if len == 0 || !dir.returns() {
            return Ok(());
        }
        let Returning { buffer, .. } = self.returning.next().ok_or(Errno::EIO)?;
        self.push_returned(len, &buffer)
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        self.returned_args.copy(ptr).ok_or(Errno::EIO)?;
        let len = bytes_of::<W::Struct>(count).map_err(|_| Errno::EIO)?;
        let len = u32::try_from(len).map_err(|_| Errno::EIO)?;
        if len == 0 || !dir.returns() {
            return Ok(());
        }
        let Returning { mut buffer, sent } = self.returning.next().ok_or(Errno::EIO)?;
        if let Some(sent) = sent {
            restore_sent_fields::<W>(&mut buffer, |offset| {
                u32::read_from_prefix(sent.get(offset..)?)
                    .ok()
                    .map(|(value, _)| value)
            })
            .map_err(|_| Errno::EIO)?;
        }
        self.push_returned(len, &buffer)
    }

    fn pointers<W: Walk>(&mut self, ptr: &mut u64, _: u32) -> Result<(), Errno> {
        self.returned_args.copy(ptr).ok_or(Errno::EIO)
    }

    fn chain<L: Link>(&mut self, ptr: &mut u64) -> Result<(), Errno> {
        self.returned_args.copy(ptr).ok_or(Errno::EIO)
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        entries: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.copy_syncs(entries)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.copy_syncs(waits)?;
        self.copy_syncs(signals)
    }

    fn record_list<R: RecordList>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.returned_args.copy(ptr).ok_or(Errno::EIO)?;
        self.returned_args.copy(count).ok_or(Errno::EIO)
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Errno> {
        let succeeded = self.segments.is_some();
        match name {
            Name::NewObject {
                size,
                vm,
                export_refused,
                ..
            } if succeeded => {
                let state = self.state.as_deref_mut().ok_or(Errno::EIO)?;
                let vm = vm.map(|vm| vm.session_vm().ok_or(Errno::EIO)).transpose()?;
                let handle = self.returned_args.get(field).ok_or(Errno::EIO)?;
                *field = state
                    .objects
                    .insert(handle, size, vm, export_refused)?
                    .get();
            }
            Name::ClosedObject if succeeded => {
                let state = self.state.as_deref_mut().ok_or(Errno::EIO)?;
                if let Some(id) = ObjectId::new(*field) {
                    state.objects.remove(id);
                }
            }
            Name::NewQueue { vm, .. } if succeeded => {
                let state = self.state.as_deref_mut().ok_or(Errno::EIO)?;
                let handle = self.returned_args.get(field).ok_or(Errno::EIO)?;
                *field = state.add_queue(handle, vm)?.0.get();
            }
            Name::ClosedQueue { .. } if succeeded => {
                let state = self.state.as_deref_mut().ok_or(Errno::EIO)?;
                state.close_queue(queue_id(*field)?)?;
            }
            Name::NewVm { completion } => {
                if succeeded {
                    let state = self.state.as_deref_mut().ok_or(Errno::EIO)?;
                    let vm = self.returned_args.get(field).ok_or(Errno::EIO)?;
                    state
                        .vms
                        .add(VmId::new(vm).ok_or(Errno::EIO)?, completion)?;
                }
                return Ok(());
            }
            Name::ClosedVm { .. } => {
                if let Some(vm) = VmId::new(*field).filter(|_| succeeded) {
                    let state = self.state.as_deref_mut().ok_or(Errno::EIO)?;
                    state.close_vm(vm)?;
                }
                return Ok(());
            }
            Name::Gpu { .. } => return Ok(()),
            _ => {}
        }
        self.returned_args.copy(field).ok_or(Errno::EIO)
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Errno> {
        Err(Errno::EIO)
    }
}
