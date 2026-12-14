// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, VecDeque};
use std::mem;
use std::num::NonZeroUsize;
use std::os::unix::thread::{JoinHandleExt, RawPthread};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{self, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use ftlproxy_backend_objects::CallRefs;
use ftlproxy_executor::{CallError, CancelFlag, Disarmer, Interrupter, PendingCall, io_error};
use ftlproxy_log::Cause;
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::{ObjectId, QueueId, VmId};
use ftlproxy_wire::{Errno, Reply, RequestId, SessionId};

use crate::session::SessionContext;
use crate::shared::{Chain, Shared};

struct InFlightEntry {
    refs: CallRefs,
    cancel: CancelFlag,
    disarm: Option<Disarmer>,
}

#[derive(Default)]
struct SessionInFlight {
    entries: HashMap<u64, InFlightEntry>,
}

struct ActiveTask {
    task_id: u64,
    session: SessionId,
    generation: u64,
    tid: RawPthread,
    cancel: CancelFlag,
    disarm: Option<Disarmer>,
    interrupt: Option<Interrupter>,
}

#[derive(Default)]
struct WorkerSlot {
    active: Mutex<Option<ActiveTask>>,
}

struct WorkerEntry {
    slot: Arc<WorkerSlot>,
    handle: Option<JoinHandle<()>>,
}

struct PoolTask {
    task_id: u64,
    context: SessionContext,
    chain: Chain,
    request: RequestId,
    call: PendingCall,
    cancel: CancelFlag,
    in_flight: Arc<Mutex<SessionInFlight>>,
    drained: Arc<Condvar>,
}

#[derive(Default)]
struct PoolState {
    queue: VecDeque<PoolTask>,
    shutdown: bool,
    busy_workers: usize,
    total_workers: usize,
    next_worker_id: usize,
    workers: HashMap<usize, WorkerEntry>,
    exited: Vec<JoinHandle<()>>,
}

pub(crate) struct IoPool {
    shared: Arc<Shared>,
    warm_workers: usize,
    next_task_id: AtomicU64,
    state: Mutex<PoolState>,
    wake: Condvar,
}

impl IoPool {
    pub(crate) fn new(shared: Arc<Shared>) -> Arc<IoPool> {
        let warm_workers = thread::available_parallelism().map_or(1, NonZeroUsize::get);
        Arc::new(IoPool {
            shared,
            warm_workers,
            next_task_id: AtomicU64::new(1),
            state: Mutex::new(PoolState::default()),
            wake: Condvar::new(),
        })
    }

    fn next_task_id(&self) -> u64 {
        self.next_task_id.fetch_add(1, Ordering::Relaxed)
    }

    fn submit(self: &Arc<Self>, task: PoolTask) {
        let (reap, spawn_id) = {
            let mut state = lock(&self.state);
            let reap = mem::take(&mut state.exited);
            if state.shutdown {
                drop(state);
                self.join_all(reap);
                run_inline(task);
                return;
            }
            let available = state.total_workers.saturating_sub(state.busy_workers);
            if state.queue.len() < available {
                state.queue.push_back(task);
                drop(state);
                self.wake.notify_one();
                self.join_all(reap);
                return;
            }
            state.next_worker_id = state.next_worker_id.wrapping_add(1);
            (reap, state.next_worker_id)
        };
        self.join_all(reap);

        let slot = Arc::new(WorkerSlot::default());
        let (tid_tx, tid_rx) = mpsc::sync_channel(1);
        let pool = self.clone();
        let worker_slot = slot.clone();
        let handle = match thread::Builder::new()
            .name(format!("io-pool {spawn_id}"))
            .spawn(move || worker_loop(&pool, spawn_id, &worker_slot, &tid_rx))
        {
            Ok(handle) => handle,
            Err(error) => {
                self.shared.report(format_args!(
                    "io-pool worker could not start; running call inline: {error}"
                ));
                run_inline(task);
                return;
            }
        };

        let tid = handle.as_pthread_t();
        let mut state = lock(&self.state);
        if state.shutdown {
            drop(state);
            drop(tid_tx);
            self.join_all(vec![handle]);
            run_inline(task);
            return;
        }
        let previous = state.workers.insert(
            spawn_id,
            WorkerEntry {
                slot,
                handle: Some(handle),
            },
        );
        debug_assert!(previous.is_none());
        if tid_tx.send(tid).is_err() {
            let removed = state.workers.remove(&spawn_id);
            drop(state);
            if let Some(WorkerEntry {
                handle: Some(handle),
                ..
            }) = removed
            {
                self.join_all(vec![handle]);
            }
            run_inline(task);
            return;
        }
        state.total_workers += 1;
        state.queue.push_back(task);
        drop(state);
        self.wake.notify_one();
    }

    fn interrupt_active(&self, active: &ActiveTask) {
        if let Some(interrupt) = &active.interrupt
            && let Err(errno) = interrupt(active.tid)
            && errno != Errno::ESRCH
        {
            self.shared.report(format_args!(
                "io-pool worker interrupt failed for session {}: {}",
                active.session.0,
                io_error(errno)
            ));
        }
    }

    fn interrupt_session(&self, session: SessionId, task_ids: &[u64]) {
        let slots: Vec<Arc<WorkerSlot>> = {
            let state = lock(&self.state);
            state
                .workers
                .values()
                .map(|entry| entry.slot.clone())
                .collect()
        };
        for slot in slots {
            let active = lock(&slot.active);
            if let Some(active) = active.as_ref()
                && active.session == session
                && task_ids.contains(&active.task_id)
            {
                self.interrupt_active(active);
            }
        }
    }

    pub(crate) fn cancel_before(&self, new_generation: u64) {
        let slots: Vec<Arc<WorkerSlot>> = {
            let state = lock(&self.state);
            for task in &state.queue {
                if task.context.generation < new_generation {
                    task.cancel.cancel();
                    if let Some(disarm) = task.call.disarmer() {
                        disarm();
                    }
                }
            }
            state
                .workers
                .values()
                .map(|entry| entry.slot.clone())
                .collect()
        };
        for slot in slots {
            let active = lock(&slot.active);
            if let Some(active) = active.as_ref()
                && active.generation < new_generation
            {
                active.cancel.cancel();
                if let Some(disarm) = &active.disarm {
                    disarm();
                }
                atomic::fence(Ordering::SeqCst);
                self.interrupt_active(active);
            }
        }
    }

    pub(crate) fn shutdown(&self) {
        let handles = {
            let mut state = lock(&self.state);
            state.shutdown = true;
            self.wake.notify_all();
            let mut handles = mem::take(&mut state.exited);
            for entry in state.workers.values_mut() {
                if let Some(handle) = entry.handle.take() {
                    handles.push(handle);
                }
            }
            handles
        };
        self.join_all(handles);
    }

    fn join_all(&self, handles: Vec<JoinHandle<()>>) {
        for handle in handles {
            if handle.join().is_err() {
                self.shared.report("io-pool worker panicked");
            }
        }
    }
}

impl Drop for IoPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(pool: &IoPool, worker_id: usize, slot: &WorkerSlot, tid_rx: &Receiver<RawPthread>) {
    let Ok(tid) = tid_rx.recv() else {
        return;
    };
    loop {
        let (task, cleanup) = {
            let mut state = lock(&pool.state);
            loop {
                if let Some(task) = state.queue.pop_front() {
                    state.busy_workers += 1;
                    *lock(&slot.active) = Some(ActiveTask {
                        task_id: task.task_id,
                        session: task.context.session,
                        generation: task.context.generation,
                        tid,
                        cancel: task.cancel.clone(),
                        disarm: task.call.disarmer(),
                        interrupt: task.call.interrupter(),
                    });
                    let cleanup = WorkerCleanup {
                        pool,
                        worker_id,
                        active: Some(ActiveGuard { slot }),
                        finished: false,
                    };
                    break (task, cleanup);
                }
                if state.shutdown || state.total_workers > pool.warm_workers {
                    state.total_workers = state.total_workers.saturating_sub(1);
                    if let Some(mut entry) = state.workers.remove(&worker_id)
                        && let Some(handle) = entry.handle.take()
                    {
                        state.exited.push(handle);
                    }
                    return;
                }
                state = pool
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        if run_task(task, Some(cleanup)) {
            return;
        }
    }
}

struct ActiveGuard<'a> {
    slot: &'a WorkerSlot,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        *lock(&self.slot.active) = None;
    }
}

struct WorkerCleanup<'a> {
    pool: &'a IoPool,
    worker_id: usize,
    active: Option<ActiveGuard<'a>>,
    finished: bool,
}

impl WorkerCleanup<'_> {
    fn finish(mut self) -> bool {
        drop(self.active.take());
        self.finished = true;
        let mut state = lock(&self.pool.state);
        state.busy_workers = state.busy_workers.saturating_sub(1);
        if state.queue.is_empty()
            && (state.shutdown || state.total_workers > self.pool.warm_workers)
        {
            state.total_workers = state.total_workers.saturating_sub(1);
            if let Some(mut entry) = state.workers.remove(&self.worker_id)
                && let Some(handle) = entry.handle.take()
            {
                state.exited.push(handle);
            }
            return true;
        }
        false
    }
}

impl Drop for WorkerCleanup<'_> {
    fn drop(&mut self) {
        drop(self.active.take());
        if !self.finished {
            let mut state = lock(&self.pool.state);
            state.busy_workers = state.busy_workers.saturating_sub(1);
            state.total_workers = state.total_workers.saturating_sub(1);
            if let Some(mut entry) = state.workers.remove(&self.worker_id)
                && let Some(handle) = entry.handle.take()
            {
                state.exited.push(handle);
            }
        }
    }
}

struct InFlightGuard<'a> {
    task_id: u64,
    in_flight: &'a Mutex<SessionInFlight>,
    drained: &'a Condvar,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut in_flight = lock(self.in_flight);
        let removed = in_flight.entries.remove(&self.task_id);
        debug_assert!(removed.is_some());
        drop(in_flight);
        self.drained.notify_all();
    }
}

fn run_inline(task: PoolTask) {
    let exited = run_task(task, None);
    debug_assert!(!exited);
}

fn run_task(task: PoolTask, cleanup: Option<WorkerCleanup<'_>>) -> bool {
    let PoolTask {
        task_id,
        context,
        chain,
        request,
        call,
        cancel,
        in_flight,
        drained,
    } = task;
    let _in_flight_guard = InFlightGuard {
        task_id,
        in_flight: &in_flight,
        drained: &drained,
    };
    let cleanup = cleanup;
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| call.run(&cancel)));
    if context.generation == context.rings.shared.generation() {
        match outcome {
            Ok(Ok(executed)) => {
                context.rings.complete(
                    context.generation,
                    chain,
                    request,
                    Ok(Reply::Called(executed)),
                );
            }
            Ok(Err(CallError::Lost)) => {
                context.lose_cause(Cause::Lost);
                context.rings.complete::<Vec<u8>>(
                    context.generation,
                    chain,
                    request,
                    Err(Errno::ECANCELED),
                );
            }
            Ok(Err(error)) => {
                context.rings.complete::<Vec<u8>>(
                    context.generation,
                    chain,
                    request,
                    Err(error.errno()),
                );
            }
            Err(_) => {
                context.lose_cause(Cause::Panicked);
                context.rings.complete::<Vec<u8>>(
                    context.generation,
                    chain,
                    request,
                    Err(Errno::EIO),
                );
            }
        }
    }
    cleanup.is_some_and(WorkerCleanup::finish)
}

pub(crate) struct SessionIo {
    pool: Arc<IoPool>,
    context: SessionContext,
    in_flight: Arc<Mutex<SessionInFlight>>,
    drained: Arc<Condvar>,
}

impl SessionIo {
    pub(crate) fn new(pool: Arc<IoPool>, context: SessionContext) -> SessionIo {
        SessionIo {
            pool,
            context,
            in_flight: Arc::new(Mutex::new(SessionInFlight::default())),
            drained: Arc::new(Condvar::new()),
        }
    }

    pub(crate) fn submit(
        &self,
        chain: Chain,
        request: RequestId,
        call: PendingCall,
        refs: CallRefs,
    ) {
        let task_id = self.pool.next_task_id();
        let cancel = CancelFlag::new();
        let disarm = call.disarmer();
        {
            let mut in_flight = lock(&self.in_flight);
            let previous = in_flight.entries.insert(
                task_id,
                InFlightEntry {
                    refs,
                    cancel: cancel.clone(),
                    disarm,
                },
            );
            debug_assert!(previous.is_none());
        }
        self.pool.submit(PoolTask {
            task_id,
            context: self.context.clone(),
            chain,
            request,
            call,
            cancel,
            in_flight: self.in_flight.clone(),
            drained: self.drained.clone(),
        });
    }

    pub(crate) fn drain_object(&self, object: ObjectId) -> Result<(), CallError> {
        self.drain_matching(|refs| refs.objects.contains(&object))
    }

    pub(crate) fn drain_vm(&self, vm: VmId) -> Result<(), CallError> {
        self.drain_matching(|refs| refs.vms.contains(&vm))
    }

    pub(crate) fn drain_queue(&self, queue: QueueId) -> Result<(), CallError> {
        self.drain_matching(|refs| refs.queues.contains(&queue))
    }

    fn drain_matching(&self, matches: impl Fn(&CallRefs) -> bool) -> Result<(), CallError> {
        let mut in_flight = lock(&self.in_flight);
        while in_flight.entries.values().any(|entry| matches(&entry.refs)) {
            in_flight = self
                .drained
                .wait(in_flight)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(in_flight);
        if self.context.lost.load(Ordering::Acquire) {
            Err(CallError::Lost)
        } else {
            Ok(())
        }
    }

    pub(crate) fn cancel_and_drain_all(&self) {
        let task_ids: Vec<u64> = {
            let in_flight = lock(&self.in_flight);
            for entry in in_flight.entries.values() {
                entry.cancel.cancel();
                if let Some(disarm) = &entry.disarm {
                    disarm();
                }
            }
            in_flight.entries.keys().copied().collect()
        };
        if task_ids.is_empty() {
            return;
        }
        atomic::fence(Ordering::SeqCst);
        self.pool.interrupt_session(self.context.session, &task_ids);
        let mut in_flight = lock(&self.in_flight);
        while !in_flight.entries.is_empty() {
            in_flight = self
                .drained
                .wait(in_flight)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for SessionIo {
    fn drop(&mut self) {
        self.cancel_and_drain_all();
    }
}

#[cfg(test)]
mod tests;
