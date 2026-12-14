// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{mem, vec};

use ftlproxy_core::policy::Policy;
use ftlproxy_core::walk::{
    Backing, Binding, BoundObject, Dir, Feature, Field, Link, Name, RecordList, Rule, Signal,
    SubmittedWork, SyncUse, Syncs, Visitor, VmRef, Walk, WalkError,
};
use ftlproxy_executor::{
    CallError, CallOutcome, DeferredBind, Denied, DeniedUse, GpuAccess, MemoryChange, MemoryRun,
};
use ftlproxy_host_driver::bind::BindCompletion;
use ftlproxy_host_driver::{HostDriver, HostVendorDriver, Node};
use ftlproxy_walk::{Counterpart, Reported, walk_each, walk_each_record};
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::session::{Executed, Fence, ObjectId, QueueId, SessionVm, VmId};
use ftlproxy_wire::{Called, Errno};
use vm_memory::MmapRegion;
use zerocopy::{FromBytes, IntoBytes};

use super::{SessionState, host_buffer, query_queue_banned, queue_id};

pub(crate) struct MemoryRequest {
    pub(crate) vm: SessionVm,
    pub(crate) runs: Vec<MemoryRun>,
    pub(crate) changes: Vec<MemoryChange>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindWait {
    Synchronous,
    Deferred,
}

pub(crate) fn execute<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    args: &[u8],
    segments: &[u8],
    state: &mut SessionState,
) -> Result<Executed<Vec<u8>>, Stop> {
    execute_with_memory(
        registry,
        nr,
        args,
        segments,
        state,
        None,
        BindWait::Synchronous,
    )
    .map(|outcome| outcome.executed)
}

pub(crate) fn execute_deferred<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    args: &[u8],
    segments: &[u8],
    state: &mut SessionState,
) -> Result<CallOutcome, Stop> {
    execute_with_memory(
        registry,
        nr,
        args,
        segments,
        state,
        None,
        BindWait::Deferred,
    )
}

pub(crate) fn execute_with_memory<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    args: &[u8],
    segments: &[u8],
    state: &mut SessionState,
    memory: Option<MemoryRequest>,
    bind_wait: BindWait,
) -> Result<CallOutcome, Stop> {
    let request = args.to_vec();
    if let Some(errno) = length_failure(registry, nr, &request, segments, state)? {
        return Ok(CallOutcome {
            executed: Executed {
                called: Called {
                    result: Err(errno),
                    args: request,
                },
                fence: None,
                banned_queue: None,
            },
            deferred_bind: None,
        });
    }

    let runs = memory
        .as_ref()
        .map(|memory| memory.runs.clone().into_iter());
    let Rebuilt {
        cmd,
        args: mut returned_args,
        kept_alive: _kept_alive,
        returning,
        pending,
        exec_queue,
    } = rebuild(registry, nr, &request, segments, state, runs)?;
    let issued = issue(&*state.node, cmd, &mut returned_args);
    let mut banned_queue = None;
    if issued.is_err()
        && let Some((queue, host_handle)) = exec_queue
    {
        let banned = if state.banned.is_banned(queue) {
            true
        } else {
            let banned = query_queue_banned(
                |node, handle| registry.queue_banned(node, handle),
                &*state.node,
                host_handle,
            )
            .map_err(|_| Stop::Lost)?;
            if banned {
                state.banned.emit_if_open(queue, &state.events);
            }
            banned
        };
        if banned {
            banned_queue = Some(queue);
        }
    }
    let Settled {
        result,
        fence,
        deferred_bind,
    } = settle_issued(issued, pending, bind_wait, memory, state)?;

    let mut returned = Vec::new();
    let mut collect = Collect {
        returned_args: Counterpart::new(&mut returned_args),
        returning: returning.into_iter(),
        segments: result.is_ok().then_some(&mut returned),
        state,
    };
    let walk = registry
        .ioctl::<Collect<'_>>(nr)
        .ok_or(Denied::Unregistered(nr))?;
    walk.walk(&mut request.clone(), &mut collect)
        .map_err(|error| error.or_size(Errno::EIO))?;
    Ok(CallOutcome {
        executed: Executed {
            called: Called {
                result: result.map(|()| returned),
                args: returned_args,
            },
            fence,
            banned_queue,
        },
        deferred_bind,
    })
}

struct Settled {
    result: Result<(), Errno>,
    fence: Option<Fence>,
    deferred_bind: Option<DeferredBind>,
}

fn settle_issued(
    issued: Result<(), Errno>,
    pending: Option<Pending>,
    bind_wait: BindWait,
    memory: Option<MemoryRequest>,
    state: &mut SessionState,
) -> Result<Settled, Stop> {
    match (issued, pending, bind_wait) {
        (Ok(()), Some(Pending::Exec(fence)), _) => {
            state.fences.submitted(fence).map_err(|_| Stop::Lost)?;
            Ok(Settled {
                result: Ok(()),
                fence: Some(fence),
                deferred_bind: None,
            })
        }
        (Ok(()), Some(Pending::Bind(completion)), BindWait::Deferred) => {
            let node = state.node.clone();
            let (added, removed) = match memory {
                Some(memory) => {
                    let added = memory.runs.into_iter().map(|run| run.memory).collect();
                    let removed = state.memory.apply(memory.vm, memory.changes);
                    (added, removed)
                }
                None => (Vec::new(), Vec::new()),
            };
            let guard = PendingBindGuard::new(state.lost.clone(), added, removed);
            let deferred = DeferredBind::new(move || {
                let guard = guard;
                completion.wait(&*node)?;
                guard.complete();
                Ok(())
            });
            Ok(Settled {
                result: Ok(()),
                fence: None,
                deferred_bind: Some(deferred),
            })
        }
        (Ok(()), Some(Pending::Bind(completion)), BindWait::Synchronous) => {
            let result = completion.wait(&*state.node);
            if let Some(memory) = memory {
                if result.is_ok() {
                    drop(state.memory.apply(memory.vm, memory.changes));
                } else {
                    state.memory.retain_unknown(memory.vm, memory.runs);
                    state.mark_lost();
                    return Err(Stop::Lost);
                }
            }
            Ok(Settled {
                result,
                fence: None,
                deferred_bind: None,
            })
        }
        (issued, _, _) => {
            if let Some(memory) = memory
                && issued.is_ok()
            {
                drop(state.memory.apply(memory.vm, memory.changes));
            }
            Ok(Settled {
                result: issued,
                fence: None,
                deferred_bind: None,
            })
        }
    }
}

#[derive(Debug)]
pub(crate) enum Stop {
    Denied(Denied),
    Failed(Errno),
    Lost,
}

impl From<Errno> for Stop {
    fn from(errno: Errno) -> Stop {
        Stop::Failed(errno)
    }
}

impl From<Denied> for Stop {
    fn from(denied: Denied) -> Stop {
        Stop::Denied(denied)
    }
}

impl From<Stop> for CallError {
    fn from(stop: Stop) -> CallError {
        match stop {
            Stop::Denied(denied) => denied.into(),
            Stop::Failed(errno) => CallError::Refused(errno),
            Stop::Lost => CallError::Lost,
        }
    }
}

enum Pending {
    Exec(Fence),
    Bind(Box<dyn BindCompletion>),
}

struct PendingBindGuard {
    lost: Arc<AtomicBool>,
    added: Vec<Arc<MmapRegion>>,
    removed: Vec<Arc<MmapRegion>>,
    completed: bool,
}

impl PendingBindGuard {
    fn new(
        lost: Arc<AtomicBool>,
        added: Vec<Arc<MmapRegion>>,
        removed: Vec<Arc<MmapRegion>>,
    ) -> PendingBindGuard {
        PendingBindGuard {
            lost,
            added,
            removed,
            completed: false,
        }
    }

    fn complete(mut self) {
        self.completed = true;
    }
}

impl Drop for PendingBindGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.lost.store(true, Ordering::Release);
            mem::forget(mem::take(&mut self.added));
            mem::forget(mem::take(&mut self.removed));
        }
    }
}

fn issue(node: &dyn Node, cmd: u32, args: &mut [u8]) -> Result<(), Errno> {
    // SAFETY: the walk sized `args` as the struct of the command, and every pointer in it points
    // to a host buffer of the length that the struct gives, which lives until after the ioctl.
    unsafe { node.ioctl(cmd, args.as_mut_ptr().cast()) }
}

fn length_failure<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    request: &[u8],
    segments: &[u8],
    state: &mut SessionState,
) -> Result<Option<Errno>, Stop> {
    let lengths = registry
        .ioctl::<Reported>(nr)
        .ok_or(Denied::Unregistered(nr))?;
    let mut ask = request.to_vec();
    let mut asked = Reported::ask();
    lengths.walk(&mut ask, &mut asked).map_err(Denied::Walk)?;
    if !asked.claims() {
        return Ok(None);
    }
    let mut asking = rebuild(registry, nr, &ask, segments, state, None)?;
    if let Err(errno) = issue(&*state.node, asking.cmd, &mut asking.args) {
        return Ok(Some(errno));
    }
    let mut reported = Reported::read();
    lengths
        .walk(&mut asking.args, &mut reported)
        .map_err(|_| Errno::EIO)?;
    Ok((!reported.admits(&asked)).then_some(Errno::EINVAL))
}

struct Rebuilt {
    cmd: u32,
    args: Vec<u8>,
    kept_alive: Vec<Vec<u8>>,
    returning: Vec<Vec<u8>>,
    pending: Option<Pending>,
    exec_queue: Option<(QueueId, u32)>,
}

fn rebuild<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    request: &[u8],
    segments: &[u8],
    state: &mut SessionState,
    memory: Option<vec::IntoIter<MemoryRun>>,
) -> Result<Rebuilt, Stop> {
    let mut args = request.to_vec();
    let mut sent = segments.to_vec();
    let mut rebuild = Rebuild {
        policy: registry,
        driver: registry,
        sent: Segments::new(&mut sent),
        state,
        memory,
        kept_alive: Vec::new(),
        returning: Vec::new(),
        pending: None,
        exec_queue: None,
    };
    let walk = registry
        .ioctl::<Rebuild<'_>>(nr)
        .ok_or(Denied::Unregistered(nr))?;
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
        cmd: walk.cmd,
        args,
        kept_alive: rebuild.kept_alive,
        returning: rebuild.returning,
        pending: rebuild.pending,
        exec_queue: rebuild.exec_queue,
    })
}

fn walk_stop(error: WalkError<Stop>) -> Stop {
    match error {
        WalkError::Size { expected, got } => Denied::Walk(WalkError::Size { expected, got }).into(),
        WalkError::Visitor(stop) => stop,
    }
}

struct Rebuild<'a> {
    policy: &'a dyn Policy,
    driver: &'a dyn HostDriver,
    sent: Segments<'a>,
    state: &'a mut SessionState,
    memory: Option<vec::IntoIter<MemoryRun>>,
    kept_alive: Vec<Vec<u8>>,
    returning: Vec<Vec<u8>>,
    pending: Option<Pending>,
    exec_queue: Option<(QueueId, u32)>,
}

impl<'a> Rebuild<'a> {
    fn sent(&mut self, len: Option<usize>) -> Result<&'a mut [u8], Denied> {
        match self.sent.next() {
            Some(Ok(sent)) if len.is_none_or(|len| len == sent.len()) => Ok(sent),
            _ => Err(Denied::Segments),
        }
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
        let (signal, pending) = match work {
            SubmittedWork::Exec { queue, .. } => {
                let queue = queue_id(queue)?;
                let host_handle = self.state.queue_handle(queue)?;
                self.exec_queue = Some((queue, host_handle));
                if !self.state.signals_timeline(queue)? {
                    return Ok(None);
                }
                let (handle, fence) = self.state.fences.next(queue, host_handle)?;
                let signal = Signal::Timeline {
                    handle,
                    point: fence.point.get(),
                };
                (signal, Pending::Exec(fence))
            }
            SubmittedWork::Bind { queue, .. } => {
                let queue = queue.map(queue_id).transpose()?;
                let queue = (queue.map(|queue| self.state.queue_handle(queue))).transpose()?;
                let completion = self.driver.bind_completion(queue)?;
                (completion.signal(), Pending::Bind(completion))
            }
        };
        self.pending = Some(pending);
        Ok(Some(signal))
    }

    fn point(&mut self, ptr: &mut u64, buffer: Vec<u8>, dir: Dir) {
        *ptr = buffer.as_ptr().addr() as u64;
        if dir.returns() {
            self.returning.push(buffer);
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
        self.walk_each::<W>(structs, work)?;
        let buffer = host_buffer(len, structs)?;
        self.point(ptr, buffer, dir);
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
        self.point(ptr, table, Dir::In);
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

fn bytes_of<T>(count: u32) -> Result<usize, Errno> {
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

impl Visitor for Rebuild<'_> {
    type Error = Stop;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Stop> {
        Ok(())
    }

    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), Stop> {
        if *timeout_ns == 0 || *timeout_ns == u64::MAX {
            return Ok(());
        }
        let host_now = monotonic_ns()?;
        *timeout_ns = host_now.saturating_add(*timeout_ns);
        Ok(())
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
        let len = len as usize;
        let sent = if dir.sends() {
            self.sent(Some(len))?
        } else {
            &mut []
        };
        let buffer = host_buffer(len, sent)?;
        self.point(ptr, buffer, dir);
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

    fn syncs<S: Syncs>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Stop> {
        let len = bytes_of::<S::Struct>(*count)?;
        let mut entries = if len == 0 {
            Vec::new()
        } else {
            self.sent(Some(len))?.to_vec()
        };
        self.walk_each::<S>(&mut entries, Some(work))?;
        *ptr = 0;
        if let Some(signal) = self.signal(work)? {
            entries.extend_from_slice(S::signal(signal).as_bytes());
            *count = count.checked_add(1).ok_or(Errno::EINVAL)?;
        }
        if !entries.is_empty() {
            self.point(ptr, entries, Dir::In);
        }
        Ok(())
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
            self.point(ptr, table, Dir::In);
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
        *handle = self.state.fences.syncobj(queue).ok_or(Errno::EINVAL)?;
        Ok(())
    }

    fn user_fence(&mut self, _: &mut u64, _: &mut u64) -> Result<(), Stop> {
        Err(Errno::EINVAL.into())
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Stop> {
        let unknown = match name {
            Name::Vm { unknown } | Name::ClosedVm { unknown } | Name::VmAttributes { unknown } => {
                Some((VmRef::Created(*field), unknown))
            }
            Name::NewQueue { vm, unknown, .. } => Some((vm, unknown)),
            Name::NewObject { vm, unknown, .. } => vm.map(|vm| (vm, unknown)),
            Name::Object | Name::ClosedObject => {
                let id = ObjectId::new(*field).ok_or(Errno::ENOENT)?;
                *field = self.state.objects.handle(id)?;
                None
            }
            Name::Queue | Name::ClosedQueue => {
                *field = self.state.queue_handle(queue_id(*field)?)?;
                None
            }
            Name::NewVm { .. } => None,
        };
        match unknown {
            Some((vm, errno)) if !self.state.has_vm(vm) => Err(errno.into()),
            _ => Ok(()),
        }
    }

    fn file_vm(&mut self) -> Result<(), Stop> {
        if self.state.has_vm(VmRef::OfFile) {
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
        if let Binding::Map {
            addr,
            range,
            backing: Backing::Memory { addr: start },
            writable,
        } = binding
            && matches!(object, BoundObject::Handle(0))
        {
            let runs = self.memory.as_mut().ok_or(Errno::EINVAL)?;
            let run = runs.next().ok_or(Errno::EINVAL)?;
            let access = if writable {
                GpuAccess::ReadWrite
            } else {
                GpuAccess::Read
            };
            run.check(access, self.state.page)
                .map_err(|_| Errno::EINVAL)?;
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

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Stop> {
        Err(Denied::Walk(WalkError::Visitor(rule)).into())
    }
}

struct Nested<'r, 'a> {
    rebuild: &'r mut Rebuild<'a>,
    work: Option<SubmittedWork>,
}

impl Visitor for Nested<'_, '_> {
    type Error = Stop;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Stop> {
        Ok(())
    }

    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), Stop> {
        self.rebuild.deadline(timeout_ns)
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

    fn syncs<S: Syncs>(&mut self, _: &mut u64, _: &mut u32, _: SubmittedWork) -> Result<(), Stop> {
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

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Stop> {
        self.rebuild.deny(rule)
    }
}

struct Collect<'a> {
    returned_args: Counterpart<'a>,
    returning: vec::IntoIter<Vec<u8>>,
    segments: Option<&'a mut Vec<u8>>,
    state: &'a mut SessionState,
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
        let buffer = self.returning.next().ok_or(Errno::EIO)?;
        if let Some(list) = self.segments.as_deref_mut() {
            let returned = segment::push(list, len).map_err(|_| Errno::ENOMEM)?;
            returned.copy_from_slice(&buffer);
        }
        Ok(())
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        let len = bytes_of::<W::Struct>(count).map_err(|_| Errno::EIO)?;
        self.blob(ptr, u32::try_from(len).map_err(|_| Errno::EIO)?, dir)
    }

    fn pointers<W: Walk>(&mut self, ptr: &mut u64, _: u32) -> Result<(), Errno> {
        self.returned_args.copy(ptr).ok_or(Errno::EIO)
    }

    fn chain<L: Link>(&mut self, ptr: &mut u64) -> Result<(), Errno> {
        self.returned_args.copy(ptr).ok_or(Errno::EIO)
    }

    fn syncs<S: Syncs>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.returned_args.copy(ptr).ok_or(Errno::EIO)?;
        self.returned_args.copy(count).ok_or(Errno::EIO)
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
        let state = &mut *self.state;
        match name {
            Name::NewObject {
                size,
                vm,
                export_refused,
                ..
            } if succeeded => {
                let vm = vm.map(|vm| vm.session_vm().ok_or(Errno::EIO)).transpose()?;
                let handle = self.returned_args.get(field).ok_or(Errno::EIO)?;
                *field = state
                    .objects
                    .insert(handle, size, vm, export_refused)?
                    .get();
            }
            Name::ClosedObject if succeeded => {
                if let Some(id) = ObjectId::new(*field) {
                    state.objects.remove(id);
                }
            }
            Name::NewQueue { vm, .. } if succeeded => {
                let handle = self.returned_args.get(field).ok_or(Errno::EIO)?;
                *field = state.add_queue(handle, vm)?.0.get();
            }
            Name::ClosedQueue if succeeded => state.close_queue(queue_id(*field)?)?,
            Name::NewVm { completion } => {
                if succeeded {
                    let vm = self.returned_args.get(field).ok_or(Errno::EIO)?;
                    state.add_vm(VmId::new(vm).ok_or(Errno::EIO)?, completion);
                }
                return Ok(());
            }
            Name::ClosedVm { .. } => {
                if let Some(vm) = VmId::new(*field).filter(|_| succeeded) {
                    state.close_vm(vm);
                }
                return Ok(());
            }
            _ => {}
        }
        self.returned_args.copy(field).ok_or(Errno::EIO)
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Errno> {
        Err(Errno::EIO)
    }
}
