// SPDX-License-Identifier: GPL-3.0-only

use std::os::fd::AsRawFd;
use std::sync::atomic::AtomicU64;

use ftlproxy_core::walk::{
    Backing, Binding, BoundObject, Completion, Dir, Feature, Field, Link, NO_FILE, Name,
    RecordList, Rule, SignalSyncs, SubmittedWork, SyncArray, SyncUse, Visitor, VmRef, WaitSyncs,
    Walk,
};
use ftlproxy_executor::{Denied, DeniedUse, GpuAccess};
use ftlproxy_walk::walk_each_record;
use ftlproxy_wire::session::{ObjectId, QueueId, SessionVm};
use ftlproxy_wire::{Errno, SessionId};
use zerocopy::{FromBytes, IntoBytes};

use super::{Rebuild, bytes_of, pointer_table, rewrite_deadline, rule_stop, walk_stop, zero};
use crate::call::Stop;
use crate::{host_buffer, queue_id};

impl Visitor for Rebuild<'_> {
    type Error = Stop;

    fn args<W: Walk>(&mut self, s: &mut W::Struct) -> Result<(), Stop> {
        self.args_span = Some((std::ptr::from_ref(s).addr(), size_of::<W::Struct>()));
        W::walk(s, self)
    }

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Stop> {
        Ok(())
    }

    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), Stop> {
        if let Some((base, len)) = self.args_span {
            let addr = std::ptr::from_ref(timeout_ns).addr();
            if let Some(offset) = addr.checked_sub(base)
                && offset.is_multiple_of(align_of::<AtomicU64>())
                && offset
                    .checked_add(size_of::<u64>())
                    .is_some_and(|end| end <= len)
            {
                self.deadline_offset = Some(offset);
            }
        }
        rewrite_deadline(timeout_ns)
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Stop> {
        zero(field, Denied::MustBeZero)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Stop> {
        zero(field, Denied::Reserved)
    }

    fn blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), Stop> {
        *ptr = 0;
        if len == 0 {
            return Ok(());
        }
        let byte_len = len as usize;
        let sent = if dir.sends() {
            self.sent(Some(byte_len))?
        } else {
            &mut []
        };
        if dir.returns() {
            self.reserve_return_segment(len)?;
        }
        let buffer = host_buffer(byte_len, sent)?;
        self.point(ptr, buffer, dir, None);
        Ok(())
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Stop> {
        self.rebuild_array::<W>(ptr, count, dir, None)
    }

    fn pointers<W: Walk>(&mut self, ptr: &mut u64, count: u32) -> Result<(), Stop> {
        self.rebuild_pointers::<W>(ptr, count, None)
    }

    fn chain<L: Link>(&mut self, ptr: &mut u64) -> Result<(), Stop> {
        *ptr = 0;
        let size = size_of::<L::Struct>();
        let links = self.sent(None)?;
        self.walk_each::<L>(links, None)?;
        let mut buffer = host_buffer(links.len(), links)?;
        let start = buffer.as_ptr().addr();
        let mut next = start;
        for link in buffer.chunks_exact_mut(size) {
            let mut s = L::Struct::read_from_bytes(link).map_err(|_| Errno::EINVAL)?;
            next += size;
            *L::next(&mut s) = if next < start + links.len() {
                next as u64
            } else {
                0
            };
            s.write_to(link).map_err(|_| Errno::EINVAL)?;
        }
        if !buffer.is_empty() {
            *ptr = start as u64;
        }
        self.kept_alive.push(buffer);
        Ok(())
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        entries: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Stop> {
        self.rebuild_signal_syncs::<S>(entries, work)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Stop> {
        self.rebuild_syncs::<W>(waits, work)?;
        self.rebuild_signal_syncs::<S>(signals, work)
    }

    fn record_list<R: RecordList>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Stop> {
        let len = bytes_of::<R::Record>(*count)?;
        let mut records = if len == 0 {
            Vec::new()
        } else {
            let sent = self.sent(Some(len))?;
            let mut nested = Nested {
                rebuild: self,
                work: None,
            };
            walk_each_record::<R, _>(sent, &mut nested, work).map_err(walk_stop)?;
            host_buffer(len, sent)?
        };
        *ptr = 0;
        let mut total = *count;
        if let Some(signal) = self.signal(work)? {
            let (mut record, entry) = R::signal_record(signal);
            let entry_bytes = host_buffer(size_of::<R::SignalEntry>(), entry.as_bytes())?;
            *R::payload_ptr(&mut record) = entry_bytes.as_ptr().addr() as u64;
            self.kept_alive.push(entry_bytes);
            records
                .try_reserve(size_of::<R::Record>())
                .map_err(|_| Errno::ENOMEM)?;
            records.extend_from_slice(record.as_bytes());
            total = total.checked_add(1).ok_or(Errno::EINVAL)?;
        }
        *count = total;
        if total != 0 {
            let table = pointer_table(&records, size_of::<R::Record>(), total as usize)?;
            self.kept_alive.push(records);
            self.point(ptr, table, Dir::In, None);
        }
        Ok(())
    }

    fn syncobj(
        &mut self,
        handle: &mut u32,
        point: Option<&mut u64>,
        sync_use: SyncUse,
    ) -> Result<(), Stop> {
        if point.is_none() || sync_use == SyncUse::Signal {
            return Err(Errno::EINVAL.into());
        }
        let queue = queue_id(*handle).map_err(|_| Errno::EINVAL)?;
        let state = self.handles.live_state()?;
        *handle = state.fences.syncobj(queue).ok_or(Errno::EINVAL)?;
        Ok(())
    }

    fn user_fence(&mut self, _: &mut u64, _: &mut u64) -> Result<(), Stop> {
        Err(Errno::EINVAL.into())
    }

    fn completion(&mut self, vm: VmRef, unknown: Errno) -> Result<Option<Completion>, Stop> {
        self.handles
            .vm_completion(vm)
            .map(Some)
            .ok_or_else(|| unknown.into())
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Stop> {
        if matches!(
            name,
            Name::NewObject { .. }
                | Name::ClosedObject
                | Name::NewQueue { .. }
                | Name::ClosedQueue { .. }
                | Name::NewVm { .. }
                | Name::ClosedVm { .. }
        ) {
            self.mutates_session = true;
        }
        let unknown = match name {
            Name::Vm { unknown } => {
                let vm_ref = VmRef::Created(*field);
                self.bind_vm = vm_ref.session_vm();
                Some((vm_ref, unknown))
            }
            Name::ClosedVm { unknown } | Name::VmAttributes { unknown } => {
                Some((VmRef::Created(*field), unknown))
            }
            Name::NewQueue { vm, unknown, .. } => Some((vm, unknown)),
            Name::NewObject { vm, unknown, .. } => vm.map(|vm| (vm, unknown)),
            Name::Object => {
                let id = ObjectId::new(*field).ok_or(Errno::ENOENT)?;
                *field = self.handles.object_handle(id, Errno::ENOENT)?;
                None
            }
            Name::ClosedObject => {
                // `drm_gem_handle_delete` in drivers/gpu/drm/drm_gem.c of Linux 7.4-rc7 fails an
                // unknown handle with EINVAL, checked 2026-12-15.
                let id = ObjectId::new(*field).ok_or(Errno::EINVAL)?;
                *field = self.handles.object_handle(id, Errno::EINVAL)?;
                None
            }
            Name::Queue { unknown } | Name::ClosedQueue { unknown } => {
                let id = QueueId::new(*field).ok_or(unknown)?;
                *field = self.handles.queue_handle(id, unknown)?;
                None
            }
            Name::NewVm { .. } => None,
            Name::CharacterFile => {
                *field = match self.handles.character_file(SessionId(*field)) {
                    Some(file) => {
                        let fd = file.as_raw_fd().cast_unsigned();
                        self.kept_open.push(file);
                        fd
                    }
                    None => NO_FILE,
                };
                None
            }
            Name::Gpu { absent } => {
                if self.handles.gpu() != Some(*field) {
                    *field = absent;
                }
                None
            }
        };
        match unknown {
            Some((vm, errno)) if !self.handles.has_vm(vm) => Err(errno.into()),
            _ => Ok(()),
        }
    }

    fn file_vm(&mut self) -> Result<(), Stop> {
        if self.handles.has_vm(VmRef::OfFile) {
            self.bind_vm = Some(SessionVm::OfFile);
            Ok(())
        } else {
            Err(Errno::EINVAL.into())
        }
    }

    fn uses<F: Feature>(&mut self, used: F) -> Result<(), Stop> {
        if used.maps_process_memory() && self.memory.is_some() {
            return Ok(());
        }
        let checked = self.policy.check_use(&used);
        checked.map_err(|denied| Denied::Use(DeniedUse::new(used, denied)).into())
    }

    fn binds(&mut self, object: BoundObject<'_>, binding: Binding) -> Result<(), Stop> {
        self.mutates_session = true;
        if let Binding::Map {
            addr,
            range,
            backing: Backing::Memory { addr: start },
            writable,
        } = binding
            && matches!(object, BoundObject::Handle(0))
        {
            let page = self.handles.live_state()?.page;
            let runs = self.memory.as_mut().ok_or(Errno::EINVAL)?;
            let run = runs.next().ok_or(Errno::EINVAL)?;
            let access = if writable {
                GpuAccess::ReadWrite
            } else {
                GpuAccess::Read
            };
            run.check(access, page).map_err(|_| Errno::EINVAL)?;
            let expected = run.memory.as_ptr().addr() + run.offset;
            if run.addr != addr || run.len as u64 != range || start != expected as u64 {
                return Err(Errno::EINVAL.into());
            }
            return Ok(());
        }
        match object {
            BoundObject::Handle(handle) if *handle == 0 => Ok(()),
            BoundObject::Handle(handle) => self.names(handle, Name::Object),
            BoundObject::Memory(_) => Err(Errno::EINVAL.into()),
        }
    }

    fn mutates_session(&mut self) {
        self.mutates_session = true;
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Stop> {
        Err(rule_stop(rule))
    }
}

pub(super) struct Nested<'r, 'a> {
    pub(super) rebuild: &'r mut Rebuild<'a>,
    pub(super) work: Option<SubmittedWork>,
}

impl Visitor for Nested<'_, '_> {
    type Error = Stop;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Stop> {
        Ok(())
    }

    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), Stop> {
        rewrite_deadline(timeout_ns)
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Stop> {
        self.rebuild.must_be_zero(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Stop> {
        self.rebuild.reserved(field)
    }

    fn blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), Stop> {
        if dir.returns() {
            return Err(Errno::EINVAL.into());
        }
        self.rebuild.blob(ptr, len, dir)
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Stop> {
        if dir.returns() {
            return Err(Errno::EINVAL.into());
        }
        self.rebuild.rebuild_array::<W>(ptr, count, dir, self.work)
    }

    fn pointers<W: Walk>(&mut self, ptr: &mut u64, count: u32) -> Result<(), Stop> {
        self.rebuild.rebuild_pointers::<W>(ptr, count, self.work)
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Stop> {
        Err(Errno::EINVAL.into())
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Stop> {
        Err(Errno::EINVAL.into())
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Stop> {
        Err(Errno::EINVAL.into())
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Stop> {
        Err(Errno::EINVAL.into())
    }

    fn syncobj(
        &mut self,
        handle: &mut u32,
        point: Option<&mut u64>,
        sync_use: SyncUse,
    ) -> Result<(), Stop> {
        self.rebuild.syncobj(handle, point, sync_use)
    }

    fn user_fence(&mut self, _: &mut u64, _: &mut u64) -> Result<(), Stop> {
        match self.work {
            Some(SubmittedWork::Exec { .. }) => Ok(()),
            _ => Err(Errno::EINVAL.into()),
        }
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Stop> {
        self.rebuild.names(field, name)
    }

    fn file_vm(&mut self) -> Result<(), Stop> {
        self.rebuild.file_vm()
    }

    fn uses<F: Feature>(&mut self, used: F) -> Result<(), Stop> {
        self.rebuild.uses(used)
    }

    fn binds(&mut self, object: BoundObject<'_>, binding: Binding) -> Result<(), Stop> {
        self.rebuild.binds(object, binding)
    }

    fn mutates_session(&mut self) {
        self.rebuild.mutates_session();
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Stop> {
        self.rebuild.deny(rule)
    }
}
