// SPDX-License-Identifier: GPL-3.0-only

use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SendError, Sender, SyncSender};
use std::thread::{self, JoinHandle};

use ftlproxy_executor::{CallError, DeferredBind};
use ftlproxy_log::{Cause, Event as LogEvent};
use ftlproxy_wire::session::Executed;
use ftlproxy_wire::{Errno, Reply, RequestId, SessionId};

use crate::delivery::Rings;
use crate::display::DisplayExports;
use crate::shared::Chain;

pub(crate) struct PendingBind {
    pub(crate) chain: Chain,
    pub(crate) request: RequestId,
    pub(crate) executed: Executed<Vec<u8>>,
    pub(crate) bind: DeferredBind,
}

#[derive(Clone)]
pub(crate) struct BindWorkerContext {
    pub(crate) session: SessionId,
    pub(crate) executor: SessionId,
    pub(crate) generation: u64,
    pub(crate) lost: Arc<AtomicBool>,
    pub(crate) session_open: Arc<AtomicBool>,
    pub(crate) display: Arc<DisplayExports>,
    pub(crate) rings: Rings,
}

impl BindWorkerContext {
    fn lose(&self, errno: Errno) {
        self.lose_cause(Cause::Refused { errno: errno.get() });
    }

    fn lose_cause(&self, cause: Cause) {
        self.session_open.store(false, Ordering::Release);
        if !self.lost.swap(true, Ordering::AcqRel) {
            self.rings.shared.log.write(LogEvent::SessionFailed {
                session: self.executor.0,
                cause,
            });
            self.display.release_session(self.session);
            self.rings.lose(self.generation, self.session);
        }
    }
}

pub(crate) struct BindWorker {
    context: BindWorkerContext,
    pending: Arc<AtomicUsize>,
    worker: Option<Worker>,
}

struct Worker {
    sender: Sender<BindMessage>,
    thread: JoinHandle<()>,
}

enum BindMessage {
    Bind(Box<PendingBind>),
    Drain(SyncSender<()>),
}

impl BindWorker {
    pub(crate) fn new(context: BindWorkerContext) -> BindWorker {
        BindWorker {
            context,
            pending: Arc::new(AtomicUsize::new(0)),
            worker: None,
        }
    }

    pub(crate) fn submit(&mut self, item: PendingBind) {
        let Some(sender) = self.ensure_worker().cloned() else {
            run_pending(&self.context, item);
            return;
        };
        assert!(
            self.pending.fetch_add(1, Ordering::Relaxed) < usize::MAX,
            "pending deferred bind count overflowed"
        );
        if let Err(SendError(BindMessage::Bind(item))) =
            sender.send(BindMessage::Bind(Box::new(item)))
        {
            assert!(
                self.pending.fetch_sub(1, Ordering::Release) > 0,
                "pending deferred bind count underflowed"
            );
            run_pending(&self.context, *item);
        }
    }

    pub(crate) fn drain_or_lost(&self) -> Result<(), CallError> {
        self.drain();
        if self.context.lost.load(Ordering::Acquire) {
            Err(CallError::Lost)
        } else {
            Ok(())
        }
    }

    pub(crate) fn drain(&self) {
        let Some(worker) = &self.worker else {
            return;
        };
        if self.pending.load(Ordering::Acquire) == 0 {
            return;
        }
        let (done_tx, done_rx) = mpsc::sync_channel(0);
        if worker.sender.send(BindMessage::Drain(done_tx)).is_err() {
            self.context
                .rings
                .shared
                .report("bind completion worker exited before draining");
            self.context.lose_cause(Cause::Panicked);
            return;
        }
        if done_rx.recv().is_err() {
            self.context
                .rings
                .shared
                .report("bind completion worker exited while draining");
            self.context.lose_cause(Cause::Panicked);
        }
    }

    fn ensure_worker(&mut self) -> Option<&Sender<BindMessage>> {
        if self.worker.is_none() {
            let (sender, receiver) = mpsc::channel();
            let context = self.context.clone();
            let pending = self.pending.clone();
            let name = format!("session {} binds", self.context.session.0);
            match thread::Builder::new()
                .name(name)
                .spawn(move || run_worker(&context, &pending, &receiver))
            {
                Ok(thread) => {
                    self.worker = Some(Worker { sender, thread });
                }
                Err(error) => {
                    self.context.rings.shared.report(format_args!(
                        "bind completion worker could not start: {error}"
                    ));
                    return None;
                }
            }
        }
        self.worker.as_ref().map(|worker| &worker.sender)
    }
}

impl Drop for BindWorker {
    fn drop(&mut self) {
        if let Some(Worker { sender, thread }) = self.worker.take() {
            drop(sender);
            if thread.join().is_err() {
                self.context
                    .rings
                    .shared
                    .report("bind completion worker panicked");
            }
        }
    }
}

fn run_worker(
    context: &BindWorkerContext,
    pending: &AtomicUsize,
    receiver: &Receiver<BindMessage>,
) {
    for message in receiver {
        match message {
            BindMessage::Bind(item) => {
                run_pending(context, *item);
                assert!(
                    pending.fetch_sub(1, Ordering::Release) > 0,
                    "pending deferred bind count underflowed"
                );
            }
            BindMessage::Drain(done) => {
                if done.send(()).is_err() {
                    context
                        .rings
                        .shared
                        .report("bind completion drain waiter disappeared");
                }
            }
        }
    }
}

fn run_pending(context: &BindWorkerContext, item: PendingBind) {
    let PendingBind {
        chain,
        request,
        executed,
        bind,
    } = item;
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| bind.wait()));
    if context.generation != context.rings.shared.generation() {
        return;
    }
    match outcome {
        Ok(Ok(())) => {
            context.rings.complete(
                context.generation,
                chain,
                request,
                Ok(Reply::Called(executed)),
            );
        }
        Ok(Err(errno)) => {
            context.lose(errno);
            context
                .rings
                .complete::<Vec<u8>>(context.generation, chain, request, Err(errno));
        }
        Err(_) => {
            context.lose_cause(Cause::Panicked);
            context
                .rings
                .complete::<Vec<u8>>(context.generation, chain, request, Err(Errno::EIO));
        }
    }
}
