// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashSet;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, PoisonError};

use ftlproxy_backend_objects::{
    CallArgs, DrainTarget, Failure, Forwarded, Guest, HoldTimes, Objects, SessionOps, Shares,
};
use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::CallError;
use ftlproxy_log::{Cause, Event as LogEvent, RegionMapOutcome, RegionStep};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::{
    Fence, ObjectId, QueueWatch, SessionEvent, SessionVm, Watch, WatchId,
};
use ftlproxy_wire::{DisplayToken, Errno, Event, Loss, Reply, RequestId, SessionId, ShareId};
use vm_memory::GuestMemoryMmap;

use crate::bind_worker::{BindWorker, PendingBind};
use crate::delivery::{self, CallBudget, Rings};
use crate::display::DisplayExports;
use crate::io_pool::{IoPool, SessionIo};
use crate::shared::Chain;

#[derive(Clone)]
pub(crate) struct SessionContext {
    pub(crate) session: SessionId,
    pub(crate) executor: SessionId,
    pub(crate) generation: u64,
    pub(crate) lost: Arc<AtomicBool>,
    pub(crate) session_open: Arc<AtomicBool>,
    pub(crate) display: Arc<DisplayExports>,
    pub(crate) rings: Rings,
}

impl SessionContext {
    pub(crate) fn lose_cause(&self, cause: Cause) {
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

pub(crate) enum Message {
    Work(Work),
    ReleaseShare(Release),
    ReleaseDisplay(ReleaseDisplay),
    Event(SessionEvent),
}

pub(crate) struct Work {
    pub(crate) generation: u64,
    pub(crate) id: RequestId,
    pub(crate) chain: Chain,
    pub(crate) job: Job,
}

pub(crate) enum Job {
    Call {
        nr: u32,
        args: Vec<u8>,
        segments: Vec<u8>,
        pages: Vec<u8>,
    },
    Close,
    Map(ObjectId),
    MapFile(u64),
    UnmapFile,
    Watch(Watch),
    WatchQueue(QueueWatch),
    WatchFile(WatchId),
    CancelWatch(WatchId),
    Export {
        object: ObjectId,
        share: ShareId,
    },
    Import(ShareId),
    DefaultBindQueue(SessionVm),
    ExportDisplayBuffer(ObjectId),
    SyncDisplayBuffer(DisplayToken),
    ExportDisplayTimeline,
    SignalDisplayTimeline {
        owner: SessionId,
        token: DisplayToken,
        point: u64,
        after: Option<Fence>,
    },
    WatchDisplayTimeline {
        token: DisplayToken,
        point: u64,
    },
}

/// A [`ftlproxy_wire::Request::ReleaseDisplay`], which runs on the thread of the exporting session
/// after the requests that came before it, also once the session closed.
pub(crate) struct ReleaseDisplay {
    pub(crate) generation: u64,
    pub(crate) id: RequestId,
    pub(crate) chain: Chain,
    pub(crate) session: SessionId,
    pub(crate) token: DisplayToken,
}

impl ReleaseDisplay {
    pub(crate) fn run(self, display: &DisplayExports, rings: &Rings) {
        let ReleaseDisplay {
            generation,
            id,
            chain,
            session,
            token,
        } = self;
        if generation != rings.shared.generation() {
            return;
        }
        let released = display
            .release_token(session, token)
            .map(|()| Reply::<&[u8]>::Done);
        rings.complete(generation, chain, id, released);
    }
}

/// A [`ftlproxy_wire::Request::ReleaseShare`], which runs on the thread of the exporting session
/// after the requests that came before it, also once the session closed.
pub(crate) struct Release {
    pub(crate) generation: u64,
    pub(crate) id: RequestId,
    pub(crate) chain: Chain,
    pub(crate) share: ShareId,
}

impl Release {
    pub(crate) fn run(self, shares: &Shares, rings: &Rings) {
        let Release {
            generation,
            id,
            chain,
            share,
        } = self;
        if generation != rings.shared.generation() {
            return;
        }
        let released = shares.release(share).map(|()| Reply::<&[u8]>::Done);
        rings.complete(generation, chain, id, released);
    }
}

pub(crate) struct SessionGuest {
    pub(crate) rings: Rings,
    pub(crate) generation: u64,
    pub(crate) session: SessionId,
    pub(crate) executor: SessionId,
}

enum Ran {
    Reply(Reply<Vec<u8>>),
    Called(Forwarded),
    Closed,
}

pub(crate) struct SessionTables<'a> {
    pub(crate) shares: &'a Shares,
    pub(crate) display: Arc<DisplayExports>,
    pub(crate) open: Arc<AtomicBool>,
    pub(crate) io_pool: Arc<IoPool>,
}

pub(crate) fn run_session<R: HostVendor, S: SessionOps + ?Sized>(
    id: SessionId,
    generation: u64,
    session: Box<S>,
    objects: Objects<R, S>,
    tables: SessionTables<'_>,
    messages: &Receiver<Message>,
    rings: &Rings,
) {
    let executor = session.id();
    let context = SessionContext {
        session: id,
        executor,
        generation,
        lost: Arc::new(AtomicBool::new(false)),
        session_open: tables.open,
        display: tables.display,
        rings: rings.clone(),
    };
    let session_io = SessionIo::new(tables.io_pool, context.clone());
    let bind_worker = BindWorker::new(context.clone());
    let mut thread: SessionThread<R, S> = SessionThread {
        context,
        session_io,
        bind_worker,
        open: Some((session, objects)),
    };
    let mut deferred = None;
    while let Some(message) = deferred.take().or_else(|| messages.recv().ok()) {
        match message {
            Message::Work(work) => thread.run(work),
            Message::ReleaseShare(release) => release.run(tables.shares, rings),
            Message::ReleaseDisplay(release) => release.run(&thread.context.display, rings),
            Message::Event(event) => {
                let mut events = vec![event];
                while let Ok(message) = messages.try_recv() {
                    match message {
                        Message::Event(event) => events.push(event),
                        request @ (Message::Work(_)
                        | Message::ReleaseShare(_)
                        | Message::ReleaseDisplay(_)) => {
                            deferred = Some(request);
                            break;
                        }
                    }
                }
                thread.report(events);
            }
        }
    }
    thread.context.session_open.store(false, Ordering::Release);
    thread.context.display.release_session(id);
}

struct SessionThread<R, S: SessionOps + ?Sized> {
    context: SessionContext,
    session_io: SessionIo,
    bind_worker: BindWorker,
    open: Option<(Box<S>, Objects<R, S>)>,
}

impl<R: HostVendor, S: SessionOps + ?Sized> SessionThread<R, S> {
    fn run(&mut self, work: Work) {
        let Work {
            generation,
            id: request,
            chain,
            job,
        } = work;
        if generation != self.context.rings.shared.generation() {
            return;
        }
        let Some((session, objects)) = self.open.as_mut() else {
            self.context
                .rings
                .complete::<&[u8]>(generation, chain, request, Err(Errno::EINVAL));
            return;
        };
        if !matches!(job, Job::Close | Job::UnmapFile) && self.context.lost.load(Ordering::Acquire)
        {
            self.context
                .rings
                .complete::<&[u8]>(generation, chain, request, Err(Errno::ECANCELED));
            return;
        }
        let max_return_segments = match job_segment_budget(&chain, &job) {
            CallBudget::Segments(budget) => budget,
            short => {
                self.complete_budget_error(generation, chain, request, short);
                return;
            }
        };
        let memory = self.context.rings.shared.ram();
        let run_context = RunContext {
            id: self.context.session,
            memory: &memory,
            display: &self.context.display,
            workers: Workers {
                io: &self.session_io,
                binds: &self.bind_worker,
            },
            max_return_segments,
        };
        let run = || run_job(run_context, session.as_mut(), objects, job);
        let ran = panic::catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|_| {
            self.context.lose_cause(Cause::Panicked);
            Err(CallError::Lost.into())
        });
        if self.context.lost.load(Ordering::Acquire) {
            self.context.display.release_session(self.context.session);
        }
        let closed = matches!(ran, Ok(Ran::Closed));
        let (reply, ended) = match ran {
            Ok(Ran::Reply(reply)) => (Ok(reply), Vec::new()),
            Ok(Ran::Called(Forwarded::DeferredBind {
                executed,
                ended,
                bind,
            })) => {
                self.post(ended);
                self.bind_worker.submit(PendingBind {
                    chain,
                    request,
                    executed,
                    bind,
                });
                return;
            }
            Ok(Ran::Called(Forwarded::Concurrent { call, refs })) => {
                self.session_io.submit(chain, request, call, refs);
                return;
            }
            Ok(Ran::Called(Forwarded::Ready { executed, ended })) => {
                (Ok(Reply::Called(executed)), ended)
            }
            Ok(Ran::Closed) => {
                self.session_io.cancel_and_drain_all();
                self.bind_worker.drain();
                self.context.session_open.store(false, Ordering::Release);
                self.open = None;
                self.context.display.release_session(self.context.session);
                (Ok(Reply::SessionClosed), Vec::new())
            }
            Err(failure) => {
                let errno = failure.errno();
                self.fail(failure);
                (Err(errno), Vec::new())
            }
        };
        self.post(ended);
        self.context
            .rings
            .complete(generation, chain, request, reply);
        if closed {
            let _ended_thread = lock(&self.context.rings.shared.sessions)
                .open
                .remove(&self.context.session);
        }
    }

    fn complete_budget_error(
        &self,
        generation: u64,
        chain: Chain,
        request: RequestId,
        budget: CallBudget,
    ) {
        let reply = match budget {
            CallBudget::TooShort { needed } => Ok(Reply::TooShort { needed }),
            CallBudget::Refused(errno) => Err(errno),
            CallBudget::Segments(_) => return,
        };
        self.context
            .rings
            .complete::<&[u8]>(generation, chain, request, reply);
    }

    fn report(&mut self, events: Vec<SessionEvent>) {
        if self.context.generation != self.context.rings.shared.generation() {
            return;
        }
        let Some((session, objects)) = self.open.as_mut() else {
            return;
        };
        let memory = self.context.rings.shared.ram();
        let read_back = || objects.reported(session.as_mut(), &memory, events);
        let reported = match panic::catch_unwind(AssertUnwindSafe(read_back)) {
            Ok(reported) => reported.map_err(Cause::from),
            Err(_) => Err(Cause::Panicked),
        };
        match reported {
            Ok(reported) => {
                self.post(reported);
                if let Some((_, objects)) = &self.open {
                    objects.sync_event_routing();
                }
            }
            Err(cause) => self.context.lose_cause(cause),
        }
    }

    fn post(&self, events: Vec<SessionEvent>) {
        let rings = &self.context.rings;
        for event in events {
            if let Some(event) = guest_event(self.context.session, event, &self.context.display) {
                rings
                    .shared
                    .post(Some(&event), self.context.generation, &rings.events);
            }
        }
    }

    fn fail(&mut self, failure: Failure) {
        match failure {
            Failure::Call(CallError::Lost) => self.context.lose_cause(Cause::Lost),
            Failure::Call(_) => {}
            Failure::Denied {
                nr,
                selector,
                denied,
            } => {
                let call = denied.log_event(self.context.executor.0, nr, selector);
                self.context.rings.shared.log.write(call);
            }
            Failure::Refused {
                nr,
                selector,
                errno,
            } => self.context.rings.shared.log.write(LogEvent::CallRefused {
                session: self.context.executor.0,
                nr,
                selector,
                errno: errno.get(),
            }),
            Failure::MapRefused { object, refusal } => {
                let failed = RegionMapOutcome::Failed {
                    errno: refusal.errno().get(),
                    cause: refusal.into(),
                };
                self.context.rings.shared.log.write(LogEvent::Region {
                    session: self.context.executor.0,
                    object: object.get(),
                    step: RegionStep::Map(failed),
                });
            }
            Failure::Completion { .. }
            | Failure::RecordsDiverged { .. }
            | Failure::ImportDiverged { .. } => self.context.lose_cause(failure.into()),
        }
    }
}

#[derive(Clone, Copy)]
struct Workers<'a> {
    io: &'a SessionIo,
    binds: &'a BindWorker,
}

#[derive(Clone, Copy)]
struct RunContext<'a> {
    id: SessionId,
    memory: &'a GuestMemoryMmap,
    display: &'a DisplayExports,
    workers: Workers<'a>,
    max_return_segments: u32,
}

fn job_segment_budget(chain: &Chain, job: &Job) -> CallBudget {
    let Job::Call { args, .. } = job else {
        return CallBudget::Segments(0);
    };
    delivery::call_segment_budget(chain, args.len()).unwrap_or(CallBudget::Refused(Errno::EIO))
}

fn run_job<R: HostVendor, S: SessionOps + ?Sized>(
    context: RunContext<'_>,
    session: &mut S,
    objects: &mut Objects<R, S>,
    job: Job,
) -> Result<Ran, Failure> {
    let done = Ok(Ran::Reply(Reply::Done));
    match job {
        Job::Call {
            nr,
            args,
            segments,
            mut pages,
        } => {
            let call = CallArgs {
                nr,
                args: &args,
                segments: &segments,
                pages: &mut pages,
                max_return_segments: context.max_return_segments,
            };
            let forwarded = objects.call(session, context.memory, call, |target| match target {
                DrainTarget::Binds => context.workers.binds.drain_or_lost(),
                DrainTarget::Object(object) => context.workers.io.drain_object(object),
                DrainTarget::Vm(vm) => context.workers.io.drain_vm(vm),
                DrainTarget::Queue(queue) => context.workers.io.drain_queue(queue),
            })?;
            Ok(Ran::Called(forwarded))
        }
        Job::Map(object) => Ok(Ran::Reply(Reply::Mapped {
            offset: objects.map(session, object)?,
        })),
        Job::MapFile(len) => {
            let (offset, writable) = objects.map_file(session, len)?;
            Ok(Ran::Reply(Reply::FileMapped { offset, writable }))
        }
        Job::UnmapFile => {
            objects.unmap_file();
            done
        }
        Job::Watch(watch) => {
            objects.watch(session, context.memory, watch)?;
            done
        }
        Job::WatchQueue(watch) => {
            objects.watch_queue(session, context.memory, watch)?;
            done
        }
        Job::WatchFile(watch) => {
            objects.watch_file(session, watch)?;
            done
        }
        Job::CancelWatch(watch) => {
            objects.cancel_watch(session, watch)?;
            done
        }
        Job::Export { object, share } => {
            objects.export(session, object, share)?;
            done
        }
        Job::Import(share) => Ok(Ran::Reply(Reply::Imported {
            object: objects.import(session, share)?,
        })),
        Job::DefaultBindQueue(vm) => Ok(Ran::Reply(Reply::DefaultBindQueue {
            queue: session.as_session().default_bind_queue(vm)?,
        })),
        Job::ExportDisplayBuffer(object) => {
            let (export, size) = objects.export_display_buffer(session, context.memory, object)?;
            let token = context
                .display
                .insert_buffer(context.id, object, export, size)?;
            Ok(Ran::Reply(Reply::DisplayBufferExported { token, size }))
        }
        Job::SyncDisplayBuffer(token) => {
            let object = context.display.buffer_for_session(context.id, token)?;
            objects.sync_display_buffer(session, context.memory, object)?;
            done
        }
        Job::ExportDisplayTimeline => {
            let timeline = session.as_session().export_timeline()?;
            let token = context.display.insert_timeline(context.id, timeline)?;
            Ok(Ran::Reply(Reply::DisplayTimelineExported { token }))
        }
        Job::SignalDisplayTimeline {
            owner,
            token,
            point,
            after,
        } => {
            let timeline = context.display.timeline_for_session(owner, token)?;
            session
                .as_session()
                .signal_timeline(timeline, point, after)?;
            done
        }
        Job::WatchDisplayTimeline { token, point } => {
            if let Some(timeline) = context.display.watch_timeline(context.id, token, point)?
                && let Err(error) = session.as_session().watch_timeline(timeline, point)
            {
                context.display.unwatch_timeline(timeline, point);
                return Err(error.into());
            }
            done
        }
        Job::Close => Ok(Ran::Closed),
    }
}

fn guest_event(id: SessionId, event: SessionEvent, display: &DisplayExports) -> Option<Event> {
    match event {
        SessionEvent::FenceSignalled(fence) => Some(Event::FenceSignalled { session: id, fence }),
        SessionEvent::WatchFired { watch, result } => Some(Event::WatchFired {
            session: id,
            watch,
            result,
        }),
        SessionEvent::Lost(reason) => Some(Event::Lost(Loss::Session {
            session: id,
            reason,
        })),
        SessionEvent::TimelineSignalled { timeline, point } => {
            let (session, token) = display.complete_timeline_watch(timeline, point)?;
            Some(Event::DisplayTimelineSignalled {
                session,
                token,
                point,
            })
        }
        SessionEvent::QueueBanned(queue) => Some(Event::QueueBanned { session: id, queue }),
    }
}

impl Guest for SessionGuest {
    fn hold(&self) -> Result<(), Errno> {
        let shared = &self.rings.shared;
        let event = Event::Hold(self.session);
        shared.post(Some(&event), self.generation, &self.rings.events);
        let current = || self.generation == shared.generation();
        let held = lock(&shared.held);
        let waiting = |held: &mut HashSet<SessionId>| current() && !held.contains(&self.session);
        let mut held = shared
            .confirmed
            .wait_while(held, waiting)
            .unwrap_or_else(PoisonError::into_inner);
        if !current() {
            return Err(Errno::ECANCELED);
        }
        let _held_until_now = held.remove(&self.session);
        Ok(())
    }

    fn resume(&self, times: HoldTimes) {
        let event = Event::Resume(self.session);
        let shared = &self.rings.shared;
        shared.post(Some(&event), self.generation, &self.rings.events);
        shared.log.write(LogEvent::SessionHeld {
            session: self.executor.0,
            confirm_micros: times.confirmed.as_micros(),
            micros: times.total.as_micros(),
        });
    }
}

#[cfg(test)]
mod tests;
