// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::File;
use std::sync::Arc;
use std::vec;

use ftlproxy_core::policy::Policy;
use ftlproxy_core::walk::{
    BindQueue, Completion, Dir, Field, Rule, Signal, SignalSyncs, SubmittedWork, SyncArray, Syncs,
    Visitor, VmRef, Walk, WalkError,
};
use ftlproxy_executor::{Denied, MemoryRun};
use ftlproxy_host_driver::{HostDriver, HostVendorDriver};
use ftlproxy_walk::walk_each;
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::session::{ObjectId, QueueId, SessionVm};
use ftlproxy_wire::{Errno, SessionId, max_called_segments};
use zerocopy::IntoBytes;

use self::visit::Nested;
use super::{CallInput, Pending, PreparedIoctl, Returning, Stop};
use crate::{SessionState, host_buffer, queue_id};

mod visit;

#[derive(Default)]
pub(super) struct ResolvedNames {
    objects: HashMap<ObjectId, u32>,
    queues: HashMap<QueueId, u32>,
    vms: HashMap<SessionVm, Completion>,
    character_files: HashMap<SessionId, Arc<File>>,
    gpu: Option<u32>,
}

pub(super) enum Handles<'a> {
    Live {
        state: &'a mut SessionState,
        resolved: ResolvedNames,
    },
    Resolved(&'a ResolvedNames),
}

impl Handles<'_> {
    fn object_handle(&mut self, id: ObjectId, unknown: Errno) -> Result<u32, Errno> {
        match self {
            Handles::Live { state, resolved } => {
                let handle = state.objects.handle(id).map_err(|_| unknown)?;
                if let Some(previous) = resolved.objects.insert(id, handle) {
                    debug_assert_eq!(previous, handle);
                }
                Ok(handle)
            }
            Handles::Resolved(resolved) => resolved.objects.get(&id).copied().ok_or(unknown),
        }
    }

    fn queue_handle(&mut self, id: QueueId, unknown: Errno) -> Result<u32, Errno> {
        match self {
            Handles::Live { state, resolved } => {
                let handle = state.queue_handle(id).map_err(|_| unknown)?;
                if let Some(previous) = resolved.queues.insert(id, handle) {
                    debug_assert_eq!(previous, handle);
                }
                Ok(handle)
            }
            Handles::Resolved(resolved) => resolved.queues.get(&id).copied().ok_or(unknown),
        }
    }

    fn vm_completion(&mut self, vm: VmRef) -> Option<Completion> {
        match self {
            Handles::Live { state, resolved } => {
                let completion = state.vm_completion(vm)?;
                if let Some(session_vm) = vm.session_vm()
                    && let Some(previous) = resolved.vms.insert(session_vm, completion)
                {
                    debug_assert_eq!(previous, completion);
                }
                Some(completion)
            }
            Handles::Resolved(resolved) => vm
                .session_vm()
                .and_then(|vm| resolved.vms.get(&vm).copied()),
        }
    }

    fn character_file(&mut self, session: SessionId) -> Option<Arc<File>> {
        match self {
            Handles::Live { state, resolved } => match resolved.character_files.entry(session) {
                Entry::Occupied(known) => Some(known.get().clone()),
                Entry::Vacant(slot) => {
                    Some(slot.insert(state.character_files.get(session)?).clone())
                }
            },
            Handles::Resolved(resolved) => resolved.character_files.get(&session).cloned(),
        }
    }

    fn gpu(&self) -> Option<u32> {
        match self {
            Handles::Live { resolved, .. } => resolved.gpu,
            Handles::Resolved(resolved) => resolved.gpu,
        }
    }

    fn has_vm(&mut self, vm: VmRef) -> bool {
        self.vm_completion(vm).is_some()
    }

    fn live_state(&mut self) -> Result<&mut SessionState, Errno> {
        match self {
            Handles::Live { state, .. } => Ok(state),
            Handles::Resolved(_) => Err(Errno::EIO),
        }
    }

    fn into_resolved(self) -> ResolvedNames {
        match self {
            Handles::Live { resolved, .. } => resolved,
            Handles::Resolved(_) => ResolvedNames::default(),
        }
    }
}

pub(super) struct Rebuilt {
    pub(super) cmd: u32,
    pub(super) args: Vec<u8>,
    pub(super) kept_alive: Vec<Vec<u8>>,
    pub(super) kept_open: Vec<Arc<File>>,
    pub(super) returning: Vec<Returning>,
    pub(super) pending: Option<Pending>,
    pub(super) exec_queue: Option<(QueueId, u32)>,
    pub(super) mutates_session: bool,
    pub(super) resolved: ResolvedNames,
    pub(super) deadline_offset: Option<usize>,
}

pub(super) fn rebuild<R: HostVendorDriver>(
    registry: &R,
    call: CallInput<'_>,
    state: &mut SessionState,
    memory: Option<vec::IntoIter<MemoryRun>>,
) -> Result<Rebuilt, Stop> {
    let resolved = ResolvedNames {
        gpu: state.gpu,
        ..ResolvedNames::default()
    };
    rebuild_with_handles(registry, call, Handles::Live { state, resolved }, memory)
}

pub(super) fn rebuild_resolved<R: HostVendorDriver>(
    registry: &R,
    call: CallInput<'_>,
    resolved: &ResolvedNames,
) -> Result<PreparedIoctl, Stop> {
    let rebuilt = rebuild_with_handles(registry, call, Handles::Resolved(resolved), None)?;
    if rebuilt.mutates_session || rebuilt.pending.is_some() {
        return Err(Stop::Failed(Errno::EIO));
    }
    Ok(PreparedIoctl::from_rebuilt(rebuilt))
}

fn rebuild_with_handles<R: HostVendorDriver>(
    registry: &R,
    call: CallInput<'_>,
    handles: Handles<'_>,
    memory: Option<vec::IntoIter<MemoryRun>>,
) -> Result<Rebuilt, Stop> {
    let wire_max = max_called_segments(call.args.len()).ok_or(Errno::EINVAL)?;
    let max_return_segments =
        usize::try_from(call.max_return_segments.min(wire_max)).map_err(|_| Errno::EINVAL)?;
    let mut args = call.args.to_vec();
    let mut sent = call.segments.to_vec();
    let mut rebuild = Rebuild {
        policy: registry,
        driver: registry,
        sent: Segments::new(&mut sent),
        handles,
        memory,
        kept_alive: Vec::new(),
        kept_open: Vec::new(),
        returning: Vec::new(),
        returning_segment_bytes: 0,
        max_return_segments,
        pending: None,
        exec_queue: None,
        bind_vm: None,
        mutates_session: false,
        args_span: None,
        deadline_offset: None,
    };
    let walk = registry
        .ioctl::<Rebuild<'_>>(call.nr)
        .ok_or(Denied::Unregistered(call.nr))?;
    let cmd = walk
        .command(args.len())
        .map_err(|length| walk_stop(WalkError::Length(length)))?;
    walk.walk(&mut args, &mut rebuild).map_err(walk_stop)?;
    if rebuild.sent.next().is_some()
        || rebuild
            .memory
            .as_mut()
            .is_some_and(|runs| runs.next().is_some())
    {
        return Err(Denied::Segments.into());
    }
    Ok(Rebuilt {
        cmd,
        args,
        kept_alive: rebuild.kept_alive,
        kept_open: rebuild.kept_open,
        returning: rebuild.returning,
        pending: rebuild.pending,
        exec_queue: rebuild.exec_queue,
        mutates_session: rebuild.mutates_session,
        resolved: rebuild.handles.into_resolved(),
        deadline_offset: rebuild.deadline_offset,
    })
}

fn walk_stop(error: WalkError<Stop>) -> Stop {
    match error {
        WalkError::Length(length) => Denied::Walk(WalkError::Length(length)).into(),
        WalkError::Size { struct_size, got } => {
            Denied::Walk(WalkError::Size { struct_size, got }).into()
        }
        WalkError::Visitor(stop) => stop,
    }
}

fn rule_stop(rule: &'static dyn Rule) -> Stop {
    Denied::Walk(WalkError::Visitor(rule)).into()
}

struct Rebuild<'a> {
    policy: &'a dyn Policy,
    driver: &'a dyn HostDriver,
    sent: Segments<'a>,
    handles: Handles<'a>,
    memory: Option<vec::IntoIter<MemoryRun>>,
    kept_alive: Vec<Vec<u8>>,
    kept_open: Vec<Arc<File>>,
    returning: Vec<Returning>,
    returning_segment_bytes: usize,
    max_return_segments: usize,
    pending: Option<Pending>,
    exec_queue: Option<(QueueId, u32)>,
    bind_vm: Option<SessionVm>,
    mutates_session: bool,
    args_span: Option<(usize, usize)>,
    deadline_offset: Option<usize>,
}

impl<'a> Rebuild<'a> {
    fn sent(&mut self, len: Option<usize>) -> Result<&'a mut [u8], Denied> {
        match self.sent.next() {
            Some(Ok(sent)) if len.is_none_or(|len| len == sent.len()) => Ok(sent),
            _ => Err(Denied::Segments),
        }
    }

    fn reserve_return_segment(&mut self, len: u32) -> Result<(), Errno> {
        let encoded = segment::encoded_len(len);
        let total = self
            .returning_segment_bytes
            .checked_add(encoded)
            .ok_or(Errno::EINVAL)?;
        if total > self.max_return_segments {
            return Err(Errno::EINVAL);
        }
        self.returning_segment_bytes = total;
        Ok(())
    }

    fn walk_each<W: Walk>(
        &mut self,
        bytes: &mut [u8],
        work: Option<SubmittedWork>,
    ) -> Result<(), Stop> {
        let mut nested = Nested {
            rebuild: self,
            work,
        };
        walk_each::<W, _>(bytes, &mut nested).map_err(walk_stop)
    }

    fn signal(&mut self, work: SubmittedWork) -> Result<Option<Signal>, Errno> {
        self.mutates_session = true;
        let state = self.handles.live_state()?;
        let (signal, pending) = match (work, work.syncobj_bind_queue()) {
            (SubmittedWork::Exec { queue, .. }, _) => {
                let queue = queue_id(queue)?;
                let host_handle = state.queue_handle(queue)?;
                self.exec_queue = Some((queue, host_handle));
                if !state.signals_timeline(queue)? {
                    return Ok(None);
                }
                let (handle, fence) = state.fences.next(queue, Some(host_handle))?;
                let signal = Signal::Timeline {
                    handle,
                    point: fence.point.get(),
                };
                (signal, Pending::Exec(fence))
            }
            (SubmittedWork::Bind { .. }, Some(bind_queue)) => {
                let (bind_queue, host_handle) = match bind_queue {
                    BindQueue::Named(raw) => {
                        let queue = queue_id(raw)?;
                        (queue, Some(state.queue_handle(queue)?))
                    }
                    BindQueue::Default => {
                        let vm = self.bind_vm.ok_or(Errno::EINVAL)?;
                        (state.vms.bind_queue(vm).ok_or(Errno::EINVAL)?, None)
                    }
                };
                let (handle, fence) = state.fences.next(bind_queue, host_handle)?;
                let signal = Signal::Timeline {
                    handle,
                    point: fence.point.get(),
                };
                (signal, Pending::AsyncBind(fence))
            }
            (SubmittedWork::Bind { queue, .. }, None) => {
                let queue = queue.map(queue_id).transpose()?;
                let queue = (queue.map(|queue| state.queue_handle(queue))).transpose()?;
                let completion = self.driver.bind_completion(queue)?;
                (completion.signal(), Pending::Bind(completion))
            }
        };
        self.pending = Some(pending);
        Ok(Some(signal))
    }

    fn sent_syncs<S: Syncs>(&mut self, count: u32, work: SubmittedWork) -> Result<Vec<u8>, Stop> {
        let len = bytes_of::<S::Struct>(count)?;
        if len == 0 {
            return Ok(Vec::new());
        }
        let entries = self.sent(Some(len))?;
        self.walk_each::<S>(entries, Some(work))?;
        Ok(host_buffer(len, entries)?)
    }

    fn point_syncs(&mut self, ptr: &mut u64, entries: Vec<u8>) {
        *ptr = 0;
        if !entries.is_empty() {
            self.point(ptr, entries, Dir::In, None);
        }
    }

    fn rebuild_syncs<S: Syncs>(
        &mut self,
        SyncArray { ptr, count }: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Stop> {
        let entries = self.sent_syncs::<S>(*count, work)?;
        self.point_syncs(ptr, entries);
        Ok(())
    }

    fn rebuild_signal_syncs<S: SignalSyncs>(
        &mut self,
        SyncArray { ptr, count }: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Stop> {
        let mut entries = self.sent_syncs::<S>(*count, work)?;
        if let Some(signal) = self.signal(work)? {
            let entry = S::signal(signal).map_err(rule_stop)?;
            entries
                .try_reserve(size_of::<S::Struct>())
                .map_err(|_| Errno::ENOMEM)?;
            entries.extend_from_slice(entry.as_bytes());
            *count = count.checked_add(1).ok_or(Errno::EINVAL)?;
        }
        self.point_syncs(ptr, entries);
        Ok(())
    }

    fn point(&mut self, ptr: &mut u64, buffer: Vec<u8>, dir: Dir, sent: Option<Vec<u8>>) {
        *ptr = buffer.as_ptr().addr() as u64;
        if dir.returns() {
            self.returning.push(Returning { buffer, sent });
        } else {
            self.kept_alive.push(buffer);
        }
    }

    fn rebuild_array<W: Walk>(
        &mut self,
        ptr: &mut u64,
        count: u32,
        dir: Dir,
        work: Option<SubmittedWork>,
    ) -> Result<(), Stop> {
        let len = bytes_of::<W::Struct>(count)?;
        if !dir.sends() {
            return self.blob(ptr, u32::try_from(len).map_err(|_| Errno::EINVAL)?, dir);
        }
        *ptr = 0;
        if len == 0 {
            return Ok(());
        }
        let structs = self.sent(Some(len))?;
        if dir.returns() {
            let segment_len = u32::try_from(len).map_err(|_| Errno::EINVAL)?;
            self.reserve_return_segment(segment_len)?;
        }
        let sent = dir.returns().then(|| structs.to_vec());
        self.walk_each::<W>(structs, work)?;
        let buffer = host_buffer(len, structs)?;
        self.point(ptr, buffer, dir, sent);
        Ok(())
    }

    fn rebuild_pointers<W: Walk>(
        &mut self,
        ptr: &mut u64,
        count: u32,
        work: Option<SubmittedWork>,
    ) -> Result<(), Stop> {
        *ptr = 0;
        if count == 0 {
            return Ok(());
        }
        let len = bytes_of::<W::Struct>(count)?;
        let structs = self.sent(Some(len))?;
        self.walk_each::<W>(structs, work)?;
        let buffer = host_buffer(len, structs)?;
        let table = pointer_table(&buffer, size_of::<W::Struct>(), count as usize)?;
        self.kept_alive.push(buffer);
        self.point(ptr, table, Dir::In, None);
        Ok(())
    }
}

fn pointer_table(buffer: &[u8], element_size: usize, count: usize) -> Result<Vec<u8>, Errno> {
    let len = count.checked_mul(size_of::<u64>()).ok_or(Errno::ENOMEM)?;
    let mut table = Vec::new();
    table.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
    let start = buffer.as_ptr().addr();
    for index in 0..count {
        let addr = (start + index * element_size) as u64;
        table.extend_from_slice(&addr.to_ne_bytes());
    }
    Ok(table)
}

fn zero<T: Field>(field: &T, denied: Denied) -> Result<(), Stop> {
    if field.is_zero() {
        Ok(())
    } else {
        Err(denied.into())
    }
}

pub(super) fn bytes_of<T>(count: u32) -> Result<usize, Errno> {
    size_of::<T>()
        .checked_mul(count as usize)
        .ok_or(Errno::EINVAL)
}

fn monotonic_ns() -> Result<u64, Errno> {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let secs = u64::try_from(now.tv_sec).map_err(|_| Errno::EIO)?;
    let nsecs = u64::try_from(now.tv_nsec).map_err(|_| Errno::EIO)?;
    secs.checked_mul(1_000_000_000)
        .and_then(|ns| ns.checked_add(nsecs))
        .ok_or(Errno::EIO)
}

fn rewrite_deadline(timeout_ns: &mut u64) -> Result<(), Stop> {
    if *timeout_ns == 0 || *timeout_ns == u64::MAX {
        return Ok(());
    }
    let host_now = monotonic_ns()?;
    *timeout_ns = host_now.saturating_add(*timeout_ns);
    Ok(())
}
