// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashSet;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, PoisonError};

use ftlproxy_backend_objects::{
    CallArgs, Failure, Forwarded, Guest, HoldTimes, Objects, SessionOps, Shares,
};
use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::CallError;
use ftlproxy_log::{Cause, Event as LogEvent, RegionMapOutcome, RegionStep};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::{Fence, ObjectId, QueueWatch, SessionEvent, Watch, WatchId};
use ftlproxy_wire::{DisplayToken, Errno, Event, Loss, Reply, RequestId, SessionId, ShareId};
use vm_memory::GuestMemoryMmap;

use crate::bind_worker::{BindWorker, BindWorkerContext, PendingBind};
use crate::delivery::Rings;
use crate::display::DisplayExports;
use crate::shared::Chain;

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
    Watch(Watch),
    WatchQueue(QueueWatch),
    CancelWatch(WatchId),
    Export {
        object: ObjectId,
        share: ShareId,
    },
    Import(ShareId),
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
    let lost = Arc::new(AtomicBool::new(false));
    let bind_worker = BindWorker::new(BindWorkerContext {
        session: id,
        executor,
        generation,
        lost: lost.clone(),
        session_open: tables.open.clone(),
        display: tables.display.clone(),
        rings: rings.clone(),
    });
    let mut thread: SessionThread<'_, R, S> = SessionThread {
        id,
        generation,
        executor,
        bind_worker,
        open: Some((session, objects)),
        lost,
        session_open: tables.open,
        display: tables.display,
        rings,
    };
    let mut deferred = None;
    while let Some(message) = deferred.take().or_else(|| messages.recv().ok()) {
        match message {
            Message::Work(work) => thread.run(work),
            Message::ReleaseShare(release) => release.run(tables.shares, rings),
            Message::ReleaseDisplay(release) => release.run(&thread.display, rings),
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
    thread.session_open.store(false, Ordering::Release);
    thread.display.release_session(id);
}

struct SessionThread<'a, R, S: SessionOps + ?Sized> {
    id: SessionId,
    generation: u64,
    executor: SessionId,
    bind_worker: BindWorker,
    open: Option<(Box<S>, Objects<R, S>)>,
    lost: Arc<AtomicBool>,
    session_open: Arc<AtomicBool>,
    display: Arc<DisplayExports>,
    rings: &'a Rings,
}

impl<R: HostVendor, S: SessionOps + ?Sized> SessionThread<'_, R, S> {
    fn run(&mut self, work: Work) {
        let Work {
            generation,
            id: request,
            chain,
            job,
        } = work;
        let rings = self.rings;
        if generation != rings.shared.generation() {
            return;
        }
        let Some((session, objects)) = self.open.as_mut() else {
            rings.complete::<&[u8]>(generation, chain, request, Err(Errno::EINVAL));
            return;
        };
        if !matches!(job, Job::Close) && self.lost.load(Ordering::Acquire) {
            rings.complete::<&[u8]>(generation, chain, request, Err(Errno::ECANCELED));
            return;
        }
        let memory = rings.shared.ram();
        let id = self.id;
        let display = &self.display;
        let bind_worker = &self.bind_worker;
        let run = || {
            run_job(
                id,
                session.as_mut(),
                objects,
                &memory,
                display,
                bind_worker,
                job,
            )
        };
        let ran = panic::catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|_| {
            self.log(Cause::Panicked);
            Err(CallError::Lost.into())
        });
        if self.lost.load(Ordering::Acquire) {
            self.display.release_session(self.id);
        }
        let closed = matches!(ran, Ok(Ran::Closed));
        let (reply, ended) = match ran {
            Ok(Ran::Reply(reply)) => (Ok(reply), Vec::new()),
            Ok(Ran::Called(Forwarded {
                executed,
                ended,
                deferred_bind: Some(bind),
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
            Ok(Ran::Called(Forwarded {
                executed,
                ended,
                deferred_bind: None,
            })) => (Ok(Reply::Called(executed)), ended),
            Ok(Ran::Closed) => {
                self.bind_worker.drain();
                self.session_open.store(false, Ordering::Release);
                self.open = None;
                self.display.release_session(self.id);
                (Ok(Reply::SessionClosed), Vec::new())
            }
            Err(failure) => {
                let errno = failure.errno();
                self.fail(failure);
                (Err(errno), Vec::new())
            }
        };
        self.post(ended);
        rings.complete(generation, chain, request, reply);
        if closed {
            let _ended_thread = lock(&rings.shared.sessions).open.remove(&self.id);
        }
    }

    fn report(&mut self, events: Vec<SessionEvent>) {
        let rings = self.rings;
        if self.generation != rings.shared.generation() {
            return;
        }
        let Some((session, objects)) = self.open.as_mut() else {
            return;
        };
        let memory = rings.shared.ram();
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
            Err(cause) => {
                self.log(cause);
                self.lose();
            }
        }
    }

    fn post(&self, events: Vec<SessionEvent>) {
        let rings = self.rings;
        for event in events {
            if let Some(event) = guest_event(self.id, event, &self.display) {
                rings
                    .shared
                    .post(Some(&event), self.generation, &rings.events);
            }
        }
    }

    fn fail(&mut self, failure: Failure) {
        match failure {
            Failure::Call(CallError::Lost) => self.lose(),
            Failure::Call(_) => {}
            Failure::Denied {
                nr,
                selector,
                denied,
            } => {
                let call = denied.log_event(self.executor.0, nr, selector);
                self.rings.shared.log.write(call);
            }
            Failure::Refused {
                nr,
                selector,
                errno,
            } => self.rings.shared.log.write(LogEvent::CallRefused {
                session: self.executor.0,
                nr,
                selector,
                errno: errno.get(),
            }),
            Failure::MapRefused { object, refusal } => {
                let failed = RegionMapOutcome::Failed {
                    errno: refusal.errno().get(),
                    cause: refusal.into(),
                };
                self.rings.shared.log.write(LogEvent::Region {
                    session: self.executor.0,
                    object: object.get(),
                    step: RegionStep::Map(failed),
                });
            }
            Failure::Completion { .. }
            | Failure::RecordsDiverged { .. }
            | Failure::ImportDiverged { .. } => {
                self.log(failure.into());
                self.lose();
            }
        }
    }

    fn log(&self, cause: Cause) {
        let session = self.executor.0;
        let failed = LogEvent::SessionFailed { session, cause };
        self.rings.shared.log.write(failed);
    }

    fn lose(&mut self) {
        self.session_open.store(false, Ordering::Release);
        if !self.lost.swap(true, Ordering::AcqRel) {
            self.display.release_session(self.id);
            self.rings.lose(self.generation, self.id);
        }
    }
}

fn run_job<R: HostVendor, S: SessionOps + ?Sized>(
    id: SessionId,
    session: &mut S,
    objects: &mut Objects<R, S>,
    memory: &GuestMemoryMmap,
    display: &DisplayExports,
    bind_worker: &BindWorker,
    job: Job,
) -> Result<Ran, Failure> {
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
            };
            let forwarded = objects.call(session, memory, call, || bind_worker.drain_or_lost())?;
            Ok(Ran::Called(forwarded))
        }
        Job::Map(object) => {
            let offset = objects.map(session, object)?;
            Ok(Ran::Reply(Reply::Mapped { offset }))
        }
        Job::Watch(watch) => {
            objects.watch(session, memory, watch)?;
            Ok(Ran::Reply(Reply::Done))
        }
        Job::WatchQueue(watch) => {
            objects.watch_queue(session, memory, watch)?;
            Ok(Ran::Reply(Reply::Done))
        }
        Job::CancelWatch(watch) => {
            objects.cancel_watch(session, watch)?;
            Ok(Ran::Reply(Reply::Done))
        }
        Job::Export { object, share } => {
            objects.export(session, object, share)?;
            Ok(Ran::Reply(Reply::Done))
        }
        Job::Import(share) => {
            let object = objects.import(session, share)?;
            Ok(Ran::Reply(Reply::Imported { object }))
        }
        Job::ExportDisplayBuffer(object) => {
            let (export, size) = objects.export_display_buffer(session, memory, object)?;
            let token = display.insert_buffer(id, object, export, size)?;
            Ok(Ran::Reply(Reply::DisplayBufferExported { token, size }))
        }
        Job::SyncDisplayBuffer(token) => {
            let object = display.buffer_for_session(id, token)?;
            objects.sync_display_buffer(session, memory, object)?;
            Ok(Ran::Reply(Reply::Done))
        }
        Job::ExportDisplayTimeline => {
            let timeline = session.as_session().export_timeline()?;
            let token = display.insert_timeline(id, timeline)?;
            Ok(Ran::Reply(Reply::DisplayTimelineExported { token }))
        }
        Job::SignalDisplayTimeline {
            owner,
            token,
            point,
            after,
        } => {
            let timeline = display.timeline_for_session(owner, token)?;
            session
                .as_session()
                .signal_timeline(timeline, point, after)?;
            Ok(Ran::Reply(Reply::Done))
        }
        Job::WatchDisplayTimeline { token, point } => {
            if let Some(timeline) = display.watch_timeline(id, token, point)?
                && let Err(error) = session.as_session().watch_timeline(timeline, point)
            {
                display.unwatch_timeline(timeline, point);
                return Err(error.into());
            }
            Ok(Ran::Reply(Reply::Done))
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
