// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::fs::File;
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ftlproxy_core::walk::Ioctl;
use ftlproxy_executor::{
    CallError, CallOutcome, Denied, Disarmer, Interrupter, MemoryChange, MemoryRun, PendingCall,
};
use ftlproxy_host_driver::bind::BindCompletion;
use ftlproxy_host_driver::{HostVendorDriver, Node};
use ftlproxy_mutex_lock::lock;
use ftlproxy_walk::Reported;
use ftlproxy_wire::session::{Executed, Fence, QueueId, SessionVm};
use ftlproxy_wire::{Called, Errno};
use vm_memory::MmapRegion;

use self::rebuild::{Rebuilt, ResolvedNames, rebuild, rebuild_resolved};
use self::returning::Returning;
use self::settle::{
    CollectOutput, Settled, collect_executed, settle_issued_deferred, settle_issued_sync,
};
use super::{SessionState, query_queue_banned};

mod collect;
mod rebuild;
mod returning;
mod settle;

#[derive(Clone, Copy)]
pub(crate) struct CallInput<'a> {
    pub(crate) nr: u32,
    pub(crate) args: &'a [u8],
    pub(crate) segments: &'a [u8],
    pub(crate) max_return_segments: u32,
}

pub(crate) struct MemoryRequest {
    pub(crate) vm: SessionVm,
    pub(crate) runs: Vec<MemoryRun>,
    pub(crate) changes: Vec<MemoryChange>,
}

pub(crate) fn execute_sync<R: HostVendorDriver>(
    registry: &R,
    call: CallInput<'_>,
    state: &mut SessionState,
) -> Result<Executed<Vec<u8>>, Stop> {
    execute_with_memory_sync(registry, call, state, None)
}

pub(crate) fn execute_deferred<R: HostVendorDriver>(
    registry: &R,
    call: CallInput<'_>,
    state: &mut SessionState,
) -> Result<CallOutcome, Stop> {
    execute_with_memory_deferred(registry, call, state, None)
}

fn failed_executed(args: Vec<u8>, errno: Errno) -> Executed<Vec<u8>> {
    Executed {
        called: Called {
            result: Err(errno),
            args,
        },
        fence: None,
        banned_queue: None,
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
    kept_open: Vec<Arc<File>>,
    returning: Vec<Returning>,
    deadline_offset: Option<usize>,
}

impl PreparedIoctl {
    fn from_rebuilt(rebuilt: Rebuilt) -> PreparedIoctl {
        PreparedIoctl {
            cmd: rebuilt.cmd,
            args: Arc::new(AlignedArgs::from_bytes(&rebuilt.args)),
            kept_alive: rebuilt.kept_alive,
            kept_open: rebuilt.kept_open,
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
        max_return_segments: u32,
        resolved: Box<ResolvedNames>,
    },
}

type ActiveDeadline = Arc<Mutex<Option<(Arc<AlignedArgs>, usize)>>>;

fn deadline_disarmer(prepared: &PreparedConcurrent) -> (Option<Disarmer>, Option<ActiveDeadline>) {
    match prepared {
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
    }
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
    let (disarm, active_deadline) = deadline_disarmer(&prepared);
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
                    max_return_segments,
                    resolved,
                } => {
                    let asked_result = issue_aligned(&*node, &asking);
                    drop(asking.kept_alive);
                    drop(asking.kept_open);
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
                    let call = CallInput {
                        nr,
                        args: &request,
                        segments: &segments,
                        max_return_segments,
                    };
                    let rebuilt =
                        rebuild_resolved(&vendor, call, &resolved).map_err(CallError::from)?;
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
            let issued = issue_aligned(&*node, &rebuilt);
            drop(rebuilt.kept_alive);
            drop(rebuilt.kept_open);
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
    call: CallInput<'_>,
    state: &mut SessionState,
) -> Result<Option<Box<AskingLengths>>, Stop> {
    let lengths = registry
        .ioctl::<Reported>(call.nr)
        .ok_or(Denied::Unregistered(call.nr))?;
    let mut ask = call.args.to_vec();
    let mut asked = Reported::ask();
    lengths.walk(&mut ask, &mut asked).map_err(Denied::Walk)?;
    if !asked.claims() {
        return Ok(None);
    }
    let asking_call = CallInput { args: &ask, ..call };
    let asking = rebuild(registry, asking_call, state, None)?;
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
    if let Err(errno) = issue(&*state.node, &mut asking) {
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
    rebuilt: &mut Rebuilt,
) -> Result<(Result<(), Errno>, Option<QueueId>), Stop> {
    let issued = issue(&*state.node, rebuilt);
    let mut banned_queue = None;
    if issued.is_err()
        && let Some((queue, host_handle)) = rebuilt.exec_queue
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
    call: CallInput<'_>,
    state: &mut SessionState,
    memory: Option<MemoryRequest>,
) -> Result<Executed<Vec<u8>>, Stop> {
    let request = call.args.to_vec();
    let call = CallInput {
        args: &request,
        ..call
    };
    if let Some(check) = prepare_length_check(registry, call, state)?
        && let Some(errno) =
            run_length_check_sync(&check.lengths, &check.asked, check.asking, state)?
    {
        return Ok(failed_executed(request, errno));
    }
    let runs = memory
        .as_ref()
        .map(|memory| memory.runs.clone().into_iter());
    let mut rebuilt = rebuild(registry, call, state, runs)?;
    let (issued, banned_queue) = issue_sync(registry, state, &mut rebuilt)?;
    let (result, fence) = settle_issued_sync(issued, rebuilt.pending, memory, state)?;
    collect_executed(
        registry,
        call.nr,
        &request,
        CollectOutput {
            returned_args: rebuilt.args,
            returning: rebuilt.returning,
            result,
            fence,
            banned_queue,
        },
        Some(state),
    )
}

pub(crate) fn execute_with_memory_deferred<R: HostVendorDriver>(
    registry: &R,
    call: CallInput<'_>,
    state: &mut SessionState,
    memory: Option<MemoryRequest>,
) -> Result<CallOutcome, Stop> {
    let request = call.args.to_vec();
    let call = CallInput {
        args: &request,
        ..call
    };
    let allow_concurrent = memory.is_none();
    if let Some(check) = prepare_length_check(registry, call, state)? {
        let AskingLengths {
            lengths,
            asked,
            asking,
        } = *check;
        if allow_concurrent && !asking.mutates_session && asking.pending.is_none() {
            let resolved = Box::new(asking.resolved);
            let asking = Rebuilt {
                resolved: ResolvedNames::default(),
                ..asking
            };
            let prepared = PreparedConcurrent::WithLengthCheck {
                asking: PreparedIoctl::from_rebuilt(asking),
                asked,
                segments: call.segments.to_vec(),
                max_return_segments: call.max_return_segments,
                resolved,
            };
            return Ok(CallOutcome::Concurrent(pending_call(
                registry,
                call.nr,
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
    let mut rebuilt = rebuild(registry, call, state, runs)?;
    if allow_concurrent && !rebuilt.mutates_session && rebuilt.pending.is_none() {
        let prepared = PreparedConcurrent::Direct(PreparedIoctl::from_rebuilt(rebuilt));
        return Ok(CallOutcome::Concurrent(pending_call(
            registry,
            call.nr,
            request,
            prepared,
            state.node.clone(),
        )));
    }
    let (issued, banned_queue) = issue_sync(registry, state, &mut rebuilt)?;
    let Settled {
        result,
        fence,
        deferred_bind,
    } = settle_issued_deferred(issued, rebuilt.pending, memory, state)?;

    let executed = collect_executed(
        registry,
        call.nr,
        &request,
        CollectOutput {
            returned_args: rebuilt.args,
            returning: rebuilt.returning,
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

fn issue(node: &dyn Node, rebuilt: &mut Rebuilt) -> Result<(), Errno> {
    // SAFETY: an ioctl reads and writes memory through the pointers in its argument bytes, which
    // safe code cannot check. `rebuild` made `rebuilt`: `cmd` encodes the length of `args`, and
    // every pointer that the walk visits points to a host buffer that has the length set in the
    // struct and lives as long as `rebuilt`. The walks of the registered vendor crates visit every
    // field that holds an address through which the callee reads or writes memory, and their
    // payload checks fail for every payload in which the callee reads an address, as the
    // documentation of `Walk` and `PayloadWalk` requires.
    unsafe { node.ioctl(rebuilt.cmd, rebuilt.args.as_mut_ptr().cast()) }
}

fn issue_aligned(node: &dyn Node, prepared: &PreparedIoctl) -> Result<(), Errno> {
    // SAFETY: as in `issue`, for a `PreparedIoctl` that `PreparedIoctl::from_rebuilt` made from a
    // `Rebuilt`. `AlignedArgs` stores the bytes in words aligned to `AtomicU64`, and
    // `AlignedArgs::disarm`, which can run concurrently, writes only through `AtomicU64`.
    unsafe { node.ioctl(prepared.cmd, prepared.args.as_mut_ptr()) }
}
