// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::{mem, vec};

use ftlproxy_core::policy::Policy;
use ftlproxy_core::walk::{
    Backing, Binding, BoundObject, Completion, Dir, Feature, Field, Ioctl, Link, Name, RecordList,
    Rule, Signal, SubmittedWork, SyncUse, Syncs, Visitor, VmRef, Walk, WalkError,
};
use ftlproxy_executor::{
    CallError, CallOutcome, DeferredBind, Denied, DeniedUse, Disarmer, GpuAccess, Interrupter,
    MemoryChange, MemoryRun, PendingCall,
};
use ftlproxy_host_driver::bind::BindCompletion;
use ftlproxy_host_driver::{HostDriver, HostVendorDriver, Node};
use ftlproxy_mutex_lock::lock;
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

pub(crate) fn execute_sync<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    args: &[u8],
    segments: &[u8],
    state: &mut SessionState,
) -> Result<Executed<Vec<u8>>, Stop> {
    execute_with_memory_sync(registry, nr, args, segments, state, None)
}

pub(crate) fn execute_deferred<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    args: &[u8],
    segments: &[u8],
    state: &mut SessionState,
) -> Result<CallOutcome, Stop> {
    execute_with_memory_deferred(registry, nr, args, segments, state, None)
}

fn failed_executed(args: Vec<u8>, errno: Errno) -> Executed<Vec<u8>> {
    Executed {
        called: Called {
            result: Err(errno),
            args,
        },
        fence: None,
        banned_queue: None,
        bind_queue: None,
    }
}

struct AlignedArgs {
    words: Box<[AtomicU64]>,
    len: usize,
}

impl AlignedArgs {
    fn from_bytes(bytes: &[u8]) -> AlignedArgs {
        let len = bytes.len();
        let mut words = Vec::with_capacity(len.div_ceil(size_of::<u64>()));
        for chunk in bytes.chunks(size_of::<u64>()) {
            let mut word = [0u8; size_of::<u64>()];
            word[..chunk.len()].copy_from_slice(chunk);
            words.push(AtomicU64::new(u64::from_ne_bytes(word)));
        }
        AlignedArgs {
            words: words.into_boxed_slice(),
            len,
        }
    }

    fn disarm(&self, byte_offset: usize) {
        debug_assert!(byte_offset.is_multiple_of(align_of::<AtomicU64>()));
        if let Some(slot) = self.words.get(byte_offset / size_of::<u64>()) {
            slot.store(0, Ordering::SeqCst);
        }
    }

    fn as_mut_ptr(&self) -> *mut c_void {
        self.words.as_ptr().cast::<c_void>().cast_mut()
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len);
        let mut remaining = self.len;
        for word in &self.words {
            let take = remaining.min(size_of::<u64>());
            let bytes = word.load(Ordering::Relaxed).to_ne_bytes();
            out.extend_from_slice(&bytes[..take]);
            remaining -= take;
        }
        out
    }
}

struct PreparedIoctl {
    cmd: u32,
    args: Arc<AlignedArgs>,
    kept_alive: Vec<Vec<u8>>,
    returning: Vec<Vec<u8>>,
    deadline_offset: Option<usize>,
}

impl PreparedIoctl {
    fn from_rebuilt(rebuilt: Rebuilt) -> PreparedIoctl {
        PreparedIoctl {
            cmd: rebuilt.cmd,
            args: Arc::new(AlignedArgs::from_bytes(&rebuilt.args)),
            kept_alive: rebuilt.kept_alive,
            returning: rebuilt.returning,
            deadline_offset: rebuilt.deadline_offset,
        }
    }
}

enum PreparedConcurrent {
    Direct(PreparedIoctl),
    WithLengthCheck {
        asking: PreparedIoctl,
        asked: Reported,
        segments: Vec<u8>,
        resolved: ResolvedNames,
    },
}

fn pending_call<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    request: Vec<u8>,
    prepared: PreparedConcurrent,
    node: Arc<dyn Node>,
) -> PendingCall {
    let interrupt_node = node.clone();
    let interrupt: Interrupter = Arc::new(move |tid| interrupt_node.interrupt(tid));
    let (disarm, active_deadline) = match &prepared {
        PreparedConcurrent::Direct(rebuilt) => {
            let disarm = rebuilt.deadline_offset.map(|offset| {
                let args = rebuilt.args.clone();
                Arc::new(move || args.disarm(offset)) as Disarmer
            });
            (disarm, None)
        }
        PreparedConcurrent::WithLengthCheck { asking, .. } => {
            if let Some(offset) = asking.deadline_offset {
                let slot = Arc::new(Mutex::new(Some((asking.args.clone(), offset))));
                let disarm_slot = slot.clone();
                let disarm: Disarmer = Arc::new(move || {
                    if let Some((args, offset)) = lock(&disarm_slot).as_ref() {
                        args.disarm(*offset);
                    }
                });
                (Some(disarm), Some(slot))
            } else {
                (None, None)
            }
        }
    };
    let vendor = *registry;
    PendingCall::new(
        move |cancel| {
            if cancel.is_cancelled() {
                return Err(CallError::Refused(Errno::ECANCELED));
            }
            let rebuilt = match prepared {
                PreparedConcurrent::Direct(rebuilt) => rebuilt,
                PreparedConcurrent::WithLengthCheck {
                    asking,
                    asked,
                    segments,
                    resolved,
                } => {
                    let asked_result = issue_aligned(&*node, asking.cmd, &asking.args);
                    drop(asking.kept_alive);
                    drop(asking.returning);
                    if cancel.is_cancelled() {
                        return Err(CallError::Refused(Errno::ECANCELED));
                    }
                    if let Err(errno) = asked_result {
                        return Ok(failed_executed(request, errno));
                    }
                    let lengths = vendor
                        .ioctl::<Reported>(nr)
                        .ok_or_else(|| CallError::from(Denied::Unregistered(nr)))?;
                    let mut asking_args = asking.args.to_bytes();
                    let mut reported = Reported::read();
                    lengths
                        .walk(&mut asking_args, &mut reported)
                        .map_err(|_| CallError::Refused(Errno::EIO))?;
                    if !reported.admits(&asked) {
                        return Ok(failed_executed(request, Errno::EINVAL));
                    }
                    if cancel.is_cancelled() {
                        return Err(CallError::Refused(Errno::ECANCELED));
                    }
                    let rebuilt = rebuild_resolved(&vendor, nr, &request, &segments, &resolved)
                        .map_err(CallError::from)?;
                    if let Some(slot) = &active_deadline {
                        *lock(slot) = rebuilt
                            .deadline_offset
                            .map(|offset| (rebuilt.args.clone(), offset));
                        if cancel.is_cancelled() {
                            return Err(CallError::Refused(Errno::ECANCELED));
                        }
                    }
                    rebuilt
                }
            };
            let issued = issue_aligned(&*node, rebuilt.cmd, &rebuilt.args);
            drop(rebuilt.kept_alive);
            if cancel.is_cancelled() {
                return Err(CallError::Refused(Errno::ECANCELED));
            }
            collect_executed(
                &vendor,
                nr,
                &request,
                CollectOutput {
                    returned_args: rebuilt.args.to_bytes(),
                    returning: rebuilt.returning,
                    result: issued,
                    fence: None,
                    banned_queue: None,
                },
                None,
            )
            .map_err(CallError::from)
        },
        Some(interrupt),
        disarm,
    )
}

struct AskingLengths {
    lengths: Ioctl<Reported>,
    asked: Reported,
    asking: Rebuilt,
}

fn prepare_length_check<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    request: &[u8],
    segments: &[u8],
    state: &mut SessionState,
) -> Result<Option<Box<AskingLengths>>, Stop> {
    let lengths = registry
        .ioctl::<Reported>(nr)
        .ok_or(Denied::Unregistered(nr))?;
    let mut ask = request.to_vec();
    let mut asked = Reported::ask();
    lengths.walk(&mut ask, &mut asked).map_err(Denied::Walk)?;
    if !asked.claims() {
        return Ok(None);
    }
    let asking = rebuild(registry, nr, &ask, segments, state, None)?;
    Ok(Some(Box::new(AskingLengths {
        lengths,
        asked,
        asking,
    })))
}

fn run_length_check_sync(
    lengths: &Ioctl<Reported>,
    asked: &Reported,
    mut asking: Rebuilt,
    state: &SessionState,
) -> Result<Option<Errno>, Stop> {
    if let Err(errno) = issue(&*state.node, asking.cmd, &mut asking.args) {
        return Ok(Some(errno));
    }
    let mut reported = Reported::read();
    lengths
        .walk(&mut asking.args, &mut reported)
        .map_err(|_| Errno::EIO)?;
    if !reported.admits(asked) {
        return Ok(Some(Errno::EINVAL));
    }
    Ok(None)
}

fn issue_sync<R: HostVendorDriver>(
    registry: &R,
    state: &SessionState,
    cmd: u32,
    returned_args: &mut [u8],
    kept_alive: Vec<Vec<u8>>,
    exec_queue: Option<(QueueId, u32)>,
) -> Result<(Result<(), Errno>, Option<QueueId>), Stop> {
    let issued = issue(&*state.node, cmd, returned_args);
    drop(kept_alive);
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
    Ok((issued, banned_queue))
}

pub(crate) fn execute_with_memory_sync<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    args: &[u8],
    segments: &[u8],
    state: &mut SessionState,
    memory: Option<MemoryRequest>,
) -> Result<Executed<Vec<u8>>, Stop> {
    let request = args.to_vec();
    if let Some(check) = prepare_length_check(registry, nr, &request, segments, state)?
        && let Some(errno) =
            run_length_check_sync(&check.lengths, &check.asked, check.asking, state)?
    {
        return Ok(failed_executed(request, errno));
    }
    let runs = memory
        .as_ref()
        .map(|memory| memory.runs.clone().into_iter());
    let Rebuilt {
        cmd,
        args: mut returned_args,
        kept_alive,
        returning,
        pending,
        exec_queue,
        mutates_session: _,
        resolved: _,
        deadline_offset: _,
    } = rebuild(registry, nr, &request, segments, state, runs)?;
    let (issued, banned_queue) = issue_sync(
        registry,
        state,
        cmd,
        &mut returned_args,
        kept_alive,
        exec_queue,
    )?;
    let (result, fence) = settle_issued_sync(issued, pending, memory, state)?;
    collect_executed(
        registry,
        nr,
        &request,
        CollectOutput {
            returned_args,
            returning,
            result,
            fence,
            banned_queue,
        },
        Some(state),
    )
}

pub(crate) fn execute_with_memory_deferred<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    args: &[u8],
    segments: &[u8],
    state: &mut SessionState,
    memory: Option<MemoryRequest>,
) -> Result<CallOutcome, Stop> {
    let request = args.to_vec();
    let allow_concurrent = memory.is_none();
    if let Some(check) = prepare_length_check(registry, nr, &request, segments, state)? {
        let AskingLengths {
            lengths,
            asked,
            asking,
        } = *check;
        if allow_concurrent && !asking.mutates_session && asking.pending.is_none() {
            let resolved = asking.resolved;
            let asking = Rebuilt {
                resolved: ResolvedNames::default(),
                ..asking
            };
            let prepared = PreparedConcurrent::WithLengthCheck {
                asking: PreparedIoctl::from_rebuilt(asking),
                asked,
                segments: segments.to_vec(),
                resolved,
            };
            return Ok(CallOutcome::Concurrent(pending_call(
                registry,
                nr,
                request,
                prepared,
                state.node.clone(),
            )));
        }
        if let Some(errno) = run_length_check_sync(&lengths, &asked, asking, state)? {
            return Ok(CallOutcome::Ready(failed_executed(request, errno)));
        }
    }

    let runs = memory
        .as_ref()
        .map(|memory| memory.runs.clone().into_iter());
    let rebuilt = rebuild(registry, nr, &request, segments, state, runs)?;
    if allow_concurrent && !rebuilt.mutates_session && rebuilt.pending.is_none() {
        let prepared = PreparedConcurrent::Direct(PreparedIoctl::from_rebuilt(rebuilt));
        return Ok(CallOutcome::Concurrent(pending_call(
            registry,
            nr,
            request,
            prepared,
            state.node.clone(),
        )));
    }
    let Rebuilt {
        cmd,
        args: mut returned_args,
        kept_alive,
        returning,
        pending,
        exec_queue,
        mutates_session: _,
        resolved: _,
        deadline_offset: _,
    } = rebuilt;
    let (issued, banned_queue) = issue_sync(
        registry,
        state,
        cmd,
        &mut returned_args,
        kept_alive,
        exec_queue,
    )?;
    let Settled {
        result,
        fence,
        deferred_bind,
    } = settle_issued_deferred(issued, pending, memory, state)?;

    let executed = collect_executed(
        registry,
        nr,
        &request,
        CollectOutput {
            returned_args,
            returning,
            result,
            fence,
            banned_queue,
        },
        Some(state),
    )?;
    Ok(match deferred_bind {
        Some(bind) => CallOutcome::DeferredBind { executed, bind },
        None => CallOutcome::Ready(executed),
    })
}

struct CollectOutput {
    returned_args: Vec<u8>,
    returning: Vec<Vec<u8>>,
    result: Result<(), Errno>,
    fence: Option<Fence>,
    banned_queue: Option<QueueId>,
}

fn collect_executed<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    request: &[u8],
    output: CollectOutput,
    state: Option<&mut SessionState>,
) -> Result<Executed<Vec<u8>>, Stop> {
    let CollectOutput {
        mut returned_args,
        returning,
        result,
        fence,
        banned_queue,
    } = output;
    let mut returned = Vec::new();
    let mut collect = Collect {
        returned_args: Counterpart::new(&mut returned_args),
        returning: returning.into_iter(),
        segments: result.is_ok().then_some(&mut returned),
        state,
        bind_queue: None,
    };
    let walk = registry
        .ioctl::<Collect<'_>>(nr)
        .ok_or(Denied::Unregistered(nr))?;
    if let Err(error) = walk.walk(&mut request.to_vec(), &mut collect) {
        if collect
            .state
            .as_ref()
            .is_some_and(|state| state.lost.load(Ordering::Acquire))
        {
            return Err(Stop::Lost);
        }
        return Err(error.or_size(Errno::EIO).into());
    }
    let bind_queue = collect.bind_queue;
    Ok(Executed {
        called: Called {
            result: result.map(|()| returned),
            args: returned_args,
        },
        fence,
        banned_queue,
        bind_queue,
    })
}

struct Settled {
    result: Result<(), Errno>,
    fence: Option<Fence>,
    deferred_bind: Option<DeferredBind>,
}

fn apply_memory(state: &mut SessionState, memory: MemoryRequest) -> Result<(), Stop> {
    let (removed, applied) = state.memory.apply(memory.vm, memory.changes);
    drop(removed);
    if applied.is_err() {
        state.mark_lost();
        return Err(Stop::Lost);
    }
    Ok(())
}

fn settle_async_bind(
    fence: Fence,
    memory: Option<MemoryRequest>,
    state: &mut SessionState,
) -> Result<(), Stop> {
    let (retained, applied) = match memory {
        Some(memory) => {
            let mut retained: Vec<Arc<MmapRegion>> =
                memory.runs.into_iter().map(|run| run.memory).collect();
            let (removed, applied) = state.memory.apply(memory.vm, memory.changes);
            retained.extend(removed);
            (retained, applied)
        }
        None => (Vec::new(), Ok(())),
    };
    if state
        .fences
        .submitted_with_retained(fence, retained)
        .is_err()
        || applied.is_err()
    {
        state.mark_lost();
        return Err(Stop::Lost);
    }
    Ok(())
}

fn settle_issued_sync(
    issued: Result<(), Errno>,
    pending: Option<Pending>,
    memory: Option<MemoryRequest>,
    state: &mut SessionState,
) -> Result<(Result<(), Errno>, Option<Fence>), Stop> {
    match (issued, pending) {
        (Ok(()), Some(Pending::Exec(fence))) => {
            state.fences.submitted(fence).map_err(|_| Stop::Lost)?;
            Ok((Ok(()), Some(fence)))
        }
        (Ok(()), Some(Pending::AsyncBind(fence))) => {
            settle_async_bind(fence, memory, state)?;
            Ok((Ok(()), Some(fence)))
        }
        (Ok(()), Some(Pending::Bind(completion))) => {
            let result = completion.wait(&*state.node);
            if let Some(memory) = memory {
                if result.is_ok() {
                    apply_memory(state, memory)?;
                } else {
                    state.memory.retain_unknown(memory.vm, memory.runs);
                    state.mark_lost();
                    return Err(Stop::Lost);
                }
            }
            Ok((result, None))
        }
        (issued, _) => {
            if let Some(memory) = memory
                && issued.is_ok()
            {
                apply_memory(state, memory)?;
            }
            Ok((issued, None))
        }
    }
}

fn settle_issued_deferred(
    issued: Result<(), Errno>,
    pending: Option<Pending>,
    memory: Option<MemoryRequest>,
    state: &mut SessionState,
) -> Result<Settled, Stop> {
    match (issued, pending) {
        (Ok(()), Some(Pending::Exec(fence))) => {
            state.fences.submitted(fence).map_err(|_| Stop::Lost)?;
            Ok(Settled {
                result: Ok(()),
                fence: Some(fence),
                deferred_bind: None,
            })
        }
        (Ok(()), Some(Pending::AsyncBind(fence))) => {
            settle_async_bind(fence, memory, state)?;
            Ok(Settled {
                result: Ok(()),
                fence: Some(fence),
                deferred_bind: None,
            })
        }
        (Ok(()), Some(Pending::Bind(completion))) => {
            let node = state.node.clone();
            let (added, removed, applied) = match memory {
                Some(memory) => {
                    let added = memory.runs.into_iter().map(|run| run.memory).collect();
                    let (removed, applied) = state.memory.apply(memory.vm, memory.changes);
                    (added, removed, applied)
                }
                None => (Vec::new(), Vec::new(), Ok(())),
            };
            let guard = PendingBindGuard::new(state.lost.clone(), added, removed);
            if applied.is_err() {
                state.mark_lost();
                return Err(Stop::Lost);
            }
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
        (issued, _) => {
            if let Some(memory) = memory
                && issued.is_ok()
            {
                apply_memory(state, memory)?;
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
    AsyncBind(Fence),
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

fn issue_aligned(node: &dyn Node, cmd: u32, args: &AlignedArgs) -> Result<(), Errno> {
    // SAFETY: the walk sized `args` as the struct of the command, `AlignedArgs` stores its exact
    // byte length aligned to `AtomicU64`, every pointer in it points to a host buffer of the
    // length that the struct gives which lives until after the ioctl, and any concurrent deadline
    // disarm writes only through `AtomicU64`.
    unsafe { node.ioctl(cmd, args.as_mut_ptr()) }
}

#[derive(Default)]
struct ResolvedNames {
    objects: HashMap<ObjectId, u32>,
    queues: HashMap<QueueId, u32>,
    vms: HashMap<SessionVm, Completion>,
}

enum Handles<'a> {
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

struct Rebuilt {
    cmd: u32,
    args: Vec<u8>,
    kept_alive: Vec<Vec<u8>>,
    returning: Vec<Vec<u8>>,
    pending: Option<Pending>,
    exec_queue: Option<(QueueId, u32)>,
    mutates_session: bool,
    resolved: ResolvedNames,
    deadline_offset: Option<usize>,
}

fn rebuild<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    request: &[u8],
    segments: &[u8],
    state: &mut SessionState,
    memory: Option<vec::IntoIter<MemoryRun>>,
) -> Result<Rebuilt, Stop> {
    rebuild_with_handles(
        registry,
        nr,
        request,
        segments,
        Handles::Live {
            state,
            resolved: ResolvedNames::default(),
        },
        memory,
    )
}

fn rebuild_resolved<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    request: &[u8],
    segments: &[u8],
    resolved: &ResolvedNames,
) -> Result<PreparedIoctl, Stop> {
    let rebuilt = rebuild_with_handles(
        registry,
        nr,
        request,
        segments,
        Handles::Resolved(resolved),
        None,
    )?;
    if rebuilt.mutates_session || rebuilt.pending.is_some() {
        return Err(Stop::Failed(Errno::EIO));
    }
    Ok(PreparedIoctl::from_rebuilt(rebuilt))
}

fn rebuild_with_handles<R: HostVendorDriver>(
    registry: &R,
    nr: u32,
    request: &[u8],
    segments: &[u8],
    handles: Handles<'_>,
    memory: Option<vec::IntoIter<MemoryRun>>,
) -> Result<Rebuilt, Stop> {
    let mut args = request.to_vec();
    let mut sent = segments.to_vec();
    let mut rebuild = Rebuild {
        policy: registry,
        driver: registry,
        sent: Segments::new(&mut sent),
        handles,
        memory,
        kept_alive: Vec::new(),
        returning: Vec::new(),
        pending: None,
        exec_queue: None,
        bind_vm: None,
        mutates_session: false,
        args_span: None,
        deadline_offset: None,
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
        mutates_session: rebuild.mutates_session,
        resolved: rebuild.handles.into_resolved(),
        deadline_offset: rebuild.deadline_offset,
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
    handles: Handles<'a>,
    memory: Option<vec::IntoIter<MemoryRun>>,
    kept_alive: Vec<Vec<u8>>,
    returning: Vec<Vec<u8>>,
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
        let (signal, pending) = match work {
            SubmittedWork::Exec { queue, .. } => {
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
            SubmittedWork::Bind {
                queue, completion, ..
            } => {
                if completion == Some(Completion::Syncobj) {
                    let (bind_queue, host_handle) = if let Some(raw) = queue {
                        let queue = queue_id(raw)?;
                        (queue, Some(state.queue_handle(queue)?))
                    } else {
                        let vm = self.bind_vm.ok_or(Errno::EINVAL)?;
                        (state.vm_bind_queue(vm)?, None)
                    };
                    let (handle, fence) = state.fences.next(bind_queue, host_handle)?;
                    let signal = Signal::Timeline {
                        handle,
                        point: fence.point.get(),
                    };
                    (signal, Pending::AsyncBind(fence))
                } else {
                    let queue = queue.map(queue_id).transpose()?;
                    let queue = (queue.map(|queue| state.queue_handle(queue))).transpose()?;
                    let completion = self.driver.bind_completion(queue)?;
                    (completion.signal(), Pending::Bind(completion))
                }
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

fn rewrite_deadline(timeout_ns: &mut u64) -> Result<(), Stop> {
    if *timeout_ns == 0 || *timeout_ns == u64::MAX {
        return Ok(());
    }
    let host_now = monotonic_ns()?;
    *timeout_ns = host_now.saturating_add(*timeout_ns);
    Ok(())
}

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

    fn mutates_session(&mut self) {
        self.rebuild.mutates_session();
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Stop> {
        self.rebuild.deny(rule)
    }
}

struct Collect<'a> {
    returned_args: Counterpart<'a>,
    returning: vec::IntoIter<Vec<u8>>,
    segments: Option<&'a mut Vec<u8>>,
    state: Option<&'a mut SessionState>,
    bind_queue: Option<QueueId>,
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
                    self.bind_queue = state.add_vm(VmId::new(vm).ok_or(Errno::EIO)?, completion)?;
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
            _ => {}
        }
        self.returned_args.copy(field).ok_or(Errno::EIO)
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Errno> {
        Err(Errno::EIO)
    }
}
