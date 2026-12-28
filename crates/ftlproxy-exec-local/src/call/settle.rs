// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;
use std::sync::atomic::Ordering;

use ftlproxy_executor::{DeferredBind, Denied};
use ftlproxy_host_driver::HostVendorDriver;
use ftlproxy_walk::Counterpart;
use ftlproxy_wire::session::{Executed, Fence, QueueId};
use ftlproxy_wire::{Called, Errno};
use vm_memory::MmapRegion;

use super::collect::Collect;
use super::{MemoryRequest, Pending, PendingBindGuard, Returning, Stop};
use crate::SessionState;

pub(super) struct CollectOutput {
    pub(super) returned_args: Vec<u8>,
    pub(super) returning: Vec<Returning>,
    pub(super) result: Result<(), Errno>,
    pub(super) fence: Option<Fence>,
    pub(super) banned_queue: Option<QueueId>,
}

pub(super) fn collect_executed<R: HostVendorDriver>(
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
    };
    let walk = registry
        .ioctl::<Collect<'_>>(nr)
        .ok_or(Denied::Unregistered(nr))?;
    if let Err(error) = walk.walk(&mut request.to_vec(), &mut collect) {
        if let Some(state) = collect.state {
            if result.is_ok() {
                state.mark_lost();
            }
            if state.lost.load(Ordering::Acquire) {
                return Err(Stop::Lost);
            }
        }
        return Err(error.or_size(Errno::EIO).into());
    }
    Ok(Executed {
        called: Called {
            result: result.map(|()| returned),
            args: returned_args,
        },
        fence,
        banned_queue,
    })
}

pub(super) struct Settled {
    pub(super) result: Result<(), Errno>,
    pub(super) fence: Option<Fence>,
    pub(super) deferred_bind: Option<DeferredBind>,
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

pub(super) fn settle_issued_sync(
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

pub(super) fn settle_issued_deferred(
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
