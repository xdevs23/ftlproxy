// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::marker::PhantomData;

use ftlproxy_core::walk::{
    Binding, BoundObject, Dir, Field, Link, RecordList, Rule, SignalSyncs, SubmittedWork,
    SyncArray, SyncUse, Visitor, WaitSyncs, Walk,
};
use ftlproxy_wire::{Buffer, Errno};
use zerocopy::{FromZeros, IntoBytes};

use super::{UserFence, WaitOnQueue, WorkKind, WorkSync, read_ptr, zero};
use crate::UserMemory;
use crate::file::File;

#[derive(Default)]
pub(super) struct CheckEntry {
    pub(super) sends: u32,
}

impl Visitor for CheckEntry {
    type Error = Errno;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn binds(&mut self, _: BoundObject<'_>, _: Binding) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncobj(&mut self, _: &mut u32, _: Option<&mut u64>, _: SyncUse) -> Result<(), Errno> {
        Ok(())
    }

    fn user_fence(&mut self, _: &mut u64, _: &mut u64) -> Result<(), Errno> {
        self.sends = self.sends.checked_add(1).ok_or(Errno::EINVAL)?;
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Errno> {
        Err(rule.errno())
    }
}

pub(super) struct WorkSyncs<'a, M, F, Entry> {
    pub(super) file: &'a mut F,
    pub(super) memory: &'a mut M,
    pub(super) user_fence: &'a mut Option<UserFence>,
    pub(super) kind: WorkKind,
    pub(super) wait_on_queue: Option<WaitOnQueue<Entry>>,
    pub(super) sync: WorkSync<Entry>,
    pub(super) signals: bool,
}

impl<M: UserMemory, F: File, Entry> Visitor for WorkSyncs<'_, M, F, Entry> {
    type Error = Errno;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn binds(&mut self, _: BoundObject<'_>, _: Binding) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncobj(
        &mut self,
        handle: &mut u32,
        point: Option<&mut u64>,
        sync_use: SyncUse,
    ) -> Result<(), Errno> {
        let point = point.map(|point| *point);
        match sync_use {
            SyncUse::Wait => {
                if let Some(wait_on_queue) = self.wait_on_queue
                    && let Some(fence) = self.file.host_fence(*handle, point)?
                {
                    self.sync = WorkSync::Wait(wait_on_queue(fence.queue.get(), fence.point.get()));
                } else {
                    self.file.wait(*handle, point)?;
                }
            }
            SyncUse::Signal => {
                self.signals |= self.kind.signals_timeline();
                self.file.signal(*handle, point)?;
            }
        }
        Ok(())
    }

    fn user_fence(&mut self, addr: &mut u64, value: &mut u64) -> Result<(), Errno> {
        if self.kind == WorkKind::Exec {
            self.sync = WorkSync::Send;
            return Ok(());
        }
        if self.user_fence.is_some() {
            return Err(Errno::EINVAL);
        }
        self.memory
            .accessible(*addr, size_of::<u64>())
            .map_err(|_| Errno::EFAULT)?;
        *self.user_fence = Some(UserFence {
            addr: *addr,
            value: *value,
        });
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Errno> {
        Err(rule.errno())
    }
}

pub(super) struct RecordSyncs<'a, M, B, F, R> {
    pub(super) memory: &'a mut M,
    pub(super) file: &'a mut F,
    pub(super) waits: &'a mut B,
    pub(super) wait_count: &'a mut u32,
    pub(super) exec: bool,
    pub(super) signals: bool,
    pub(super) record_list: PhantomData<R>,
}

impl<M: UserMemory, B: Buffer, F: File, R: RecordList> Visitor for RecordSyncs<'_, M, B, F, R> {
    type Error = Errno;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        if dir.returns() {
            return Err(Errno::EINVAL);
        }
        let addr = *ptr;
        let size = size_of::<W::Struct>() as u64;
        for index in 0..u64::from(count) {
            let offset = index.checked_mul(size).ok_or(Errno::EFAULT)?;
            let at = addr.checked_add(offset).ok_or(Errno::EFAULT)?;
            let mut entry = W::Struct::new_zeroed();
            self.memory
                .read(at, entry.as_mut_bytes())
                .map_err(|_| Errno::EFAULT)?;
            self.inline::<W>(&mut entry)?;
        }
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, ptr: &mut u64, count: u32) -> Result<(), Errno> {
        let addr = *ptr;
        for index in 0..count as usize {
            let at = read_ptr(self.memory, addr, index)?;
            let mut entry = W::Struct::new_zeroed();
            self.memory
                .read(at, entry.as_mut_bytes())
                .map_err(|_| Errno::EFAULT)?;
            self.inline::<W>(&mut entry)?;
        }
        Ok(())
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn record_list<RL: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn binds(&mut self, _: BoundObject<'_>, _: Binding) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn syncobj(
        &mut self,
        handle: &mut u32,
        point: Option<&mut u64>,
        sync_use: SyncUse,
    ) -> Result<(), Errno> {
        let point = point.map(|point| *point);
        match sync_use {
            SyncUse::Wait if self.exec => match self.file.host_fence(*handle, point)? {
                Some(fence) => {
                    let entry = R::wait_entry(fence.queue.get(), fence.point.get());
                    self.waits
                        .append(entry.as_bytes())
                        .map_err(|_| Errno::ENOMEM)?;
                    *self.wait_count = self.wait_count.checked_add(1).ok_or(Errno::ENOMEM)?;
                }
                None => self.file.wait(*handle, point)?,
            },
            SyncUse::Wait => self.file.wait(*handle, point)?,
            SyncUse::Signal => {
                self.signals |= self.exec;
                self.file.signal(*handle, point)?;
            }
        }
        Ok(())
    }

    fn user_fence(&mut self, _: &mut u64, _: &mut u64) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Errno> {
        Err(rule.errno())
    }
}
