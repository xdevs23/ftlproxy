// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;
use std::time::Instant;

use ftlproxy_core::EngineClass;
use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::walk::{
    Dir, Field, Link, Name, Queue, RecordList, Registry, Rule, SignalSyncs, SubmittedWork,
    SyncArray, Visitor, WaitSyncs, Walk,
};
use ftlproxy_executor::{
    BindCall, CallError, CallOutcome, DeferredBind, DisplayFiles, Events, Executor, FileMapping,
    InProcess, InProcessExecutor, InProcessSession, MemoryBind, MemoryError, MemoryWatch,
    ObjectFile, ObjectFileError, Session, SessionGroup,
};
use ftlproxy_log::{CallQueue, Event, GpuBytes, Log, ObjectBytes, Requested};
use ftlproxy_walk::Counterpart;
use ftlproxy_walk::sent::{self, SentSegments};
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{
    Executed, ExportId, ObjectId, Range, SessionReply, SessionRequest, SessionVm, Watch,
};
use ftlproxy_wire::{DeviceIdentity, Errno, Health, SessionFile, SessionId, WireError};

pub struct Logged<E, R> {
    inner: E,
    log: Arc<Log>,
    registry: R,
}

impl<E: Executor, R: FileRegistry + Copy + Send + Sync + 'static> Logged<E, R> {
    pub fn new(inner: E, log: Arc<Log>, registry: R) -> Logged<E, R> {
        Logged {
            inner,
            log,
            registry,
        }
    }

    fn logged<S: Session + ?Sized>(
        &self,
        file: SessionFile,
        open: impl FnOnce() -> Result<Box<S>, Errno>,
    ) -> Result<LoggedSession<S, R>, Errno> {
        let opened = (self.registry.on(file).ok_or(Errno::ENODEV))
            .and_then(|registry| Ok((open()?, registry)));
        self.log.write(match &opened {
            Ok((session, _)) => Event::SessionOpened {
                session: session.id().0,
            },
            Err(errno) => Event::SessionRefused { errno: errno.get() },
        });
        let (inner, registry) = opened?;
        Ok(LoggedSession {
            inner,
            log: self.log.clone(),
            registry,
        })
    }
}

impl<E: Executor, R: FileRegistry + Copy + Send + Sync + 'static> Executor for Logged<E, R> {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        self.inner.identity()
    }

    fn open(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(
            self.logged(file, || self.inner.open(group, events, file))?,
        ))
    }

    fn health(&self) -> Health {
        self.inner.health()
    }

    fn replies(&self) -> bool {
        self.inner.replies()
    }

    fn runs_work(&self) -> bool {
        self.inner.runs_work()
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        let released = self.inner.release_export(export);
        self.log.write(Event::ExportReleased {
            export: export.0,
            errno: released.err().map(Errno::get),
        });
        released
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        self.inner.display_files()
    }
}

impl<E: InProcessExecutor, R: FileRegistry + Copy + Send + Sync + 'static> InProcessExecutor
    for Logged<E, R>
{
    fn open_in_process(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        let open = || self.inner.open_in_process(group, events, file);
        Ok(Box::new(self.logged(file, open)?))
    }
}

struct LoggedSession<S: Session + ?Sized, R> {
    log: Arc<Log>,
    registry: R,
    inner: Box<S>,
}

impl<S: Session + ?Sized, R: Registry + Send> Session for LoggedSession<S, R> {
    fn id(&self) -> SessionId {
        self.inner.id()
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        let started = Instant::now();
        let reply = self.inner.run(request);
        let micros = started.elapsed().as_micros();
        self.log.write(self.event(request, &reply, micros));
        reply
    }

    fn call_deferred_bounded(
        &mut self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
        max_return_segments: u32,
    ) -> Result<CallOutcome, CallError> {
        let started = Instant::now();
        let outcome = self
            .inner
            .call_deferred_bounded(nr, args, segments, max_return_segments);
        self.log_deferred(nr, args, segments, started, outcome)
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        self.inner.drain_binds()
    }
}

impl<S: InProcessSession + ?Sized, R: Registry> InProcess for LoggedSession<S, R> {
    fn bind_memory(&mut self, bind: MemoryBind) -> Result<(), MemoryError> {
        let (vm, writable) = (bind.vm, bind.access.writable());
        let runs = bind.runs.iter().map(|run| GpuBytes {
            addr: run.addr,
            len: run.len as u64,
        });
        let runs = runs.collect();
        let bound = self.inner.bind_memory(bind);
        self.log.write(Event::MemoryBound {
            session: self.inner.id().0,
            vm,
            runs,
            writable,
            error: failure(&bound),
        });
        bound
    }

    fn bind_call(&mut self, call: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        let started = Instant::now();
        let (nr, args, segments) = (call.nr, call.args, call.segments);
        let executed = self.inner.bind_call(call);
        let micros = started.elapsed().as_micros();
        self.log
            .write(self.call_event(nr, args, segments, executed.as_ref(), micros));
        executed
    }

    fn bind_call_deferred(&mut self, call: BindCall<'_>) -> Result<CallOutcome, CallError> {
        let started = Instant::now();
        let (nr, args, segments) = (call.nr, call.args, call.segments);
        let outcome = self.inner.bind_call_deferred(call);
        self.log_deferred(nr, args, segments, started, outcome)
    }

    fn watch_memory(&mut self, watch: Watch, memory: MemoryWatch) -> Result<(), CallError> {
        let started = Instant::now();
        let reply = self.inner.watch_memory(watch, memory);
        let micros = started.elapsed().as_micros();
        let request = SessionRequest::Watch(watch);
        let reply = reply.map(|()| SessionReply::Done);
        self.log.write(self.event(request, &reply, micros));
        reply.map(drop)
    }

    fn unbind(&mut self, vm: SessionVm, addr: u64, len: u64) -> Result<(), MemoryError> {
        let unbound = self.inner.unbind(vm, addr, len);
        self.log.write(Event::MemoryUnbound {
            session: self.inner.id().0,
            vm,
            bytes: GpuBytes { addr, len },
            error: failure(&unbound),
        });
        unbound
    }

    fn object_file(&mut self, object: ObjectId) -> Result<ObjectFile, ObjectFileError> {
        let file = self.inner.object_file(object);
        self.log.write(Event::ObjectFile {
            session: self.inner.id().0,
            object: object.get(),
            offset: file.as_ref().ok().map(|file| file.offset),
            error: failure(&file),
        });
        file
    }

    fn file_mapping(&mut self, len: u64) -> Result<FileMapping, CallError> {
        let mapping = self.inner.file_mapping(len);
        self.log.write(Event::FileMapping {
            session: self.inner.id().0,
            len,
            writable: mapping.as_ref().ok().map(|mapping| mapping.writable),
            error: failure(&mapping),
        });
        mapping
    }
}

fn event_for_call(
    session: u32,
    nr: u32,
    selector: Option<u32>,
    executed: Result<&Executed<Vec<u8>>, &CallError>,
    micros: u128,
    queue: Option<CallQueue>,
) -> Event {
    match executed {
        Ok(executed) => Event::Call {
            session,
            nr,
            selector,
            errno: executed
                .called
                .result
                .as_ref()
                .err()
                .map(|errno| errno.get()),
            micros,
            queue,
        },
        Err(CallError::Denied(denied)) => denied.log_event(session, nr, selector),
        Err(error) => Event::CallRefused {
            session,
            nr,
            selector,
            errno: error.errno().get(),
        },
    }
}

fn failure<T, E: ToString>(result: &Result<T, E>) -> Option<String> {
    result.as_ref().err().map(ToString::to_string)
}

impl<S: Session + ?Sized, R: Registry> LoggedSession<S, R> {
    fn log_deferred(
        &self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
        started: Instant,
        outcome: Result<CallOutcome, CallError>,
    ) -> Result<CallOutcome, CallError> {
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                let micros = started.elapsed().as_micros();
                self.log
                    .write(self.call_event(nr, args, segments, Err(&error), micros));
                return Err(error);
            }
        };
        match outcome {
            CallOutcome::Ready(executed) => {
                let micros = started.elapsed().as_micros();
                self.log
                    .write(self.call_event(nr, args, segments, Ok(&executed), micros));
                Ok(CallOutcome::Ready(executed))
            }
            CallOutcome::DeferredBind { executed, bind } => {
                let log = self.log.clone();
                let session = self.inner.id().0;
                let selector = self.registry.selector(nr, args);
                let queue = self.call_queue(nr, args, segments, &executed);
                let bind = DeferredBind::new(move || {
                    let waited = bind.wait();
                    let micros = started.elapsed().as_micros();
                    let (errno, queue) = match waited {
                        Ok(()) => (None, queue),
                        Err(errno) => (Some(errno.get()), None),
                    };
                    log.write(Event::Call {
                        session,
                        nr,
                        selector,
                        errno,
                        micros,
                        queue,
                    });
                    waited
                });
                Ok(CallOutcome::DeferredBind { executed, bind })
            }
            CallOutcome::Concurrent(pending) => {
                let log = self.log.clone();
                let session = self.inner.id().0;
                let selector = self.registry.selector(nr, args);
                Ok(CallOutcome::Concurrent(pending.map_result(move |result| {
                    let micros = started.elapsed().as_micros();
                    log.write(event_for_call(
                        session,
                        nr,
                        selector,
                        result.as_ref(),
                        micros,
                        None,
                    ));
                    result
                })))
            }
        }
    }

    fn call_event(
        &self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
        executed: Result<&Executed<Vec<u8>>, &CallError>,
        micros: u128,
    ) -> Event {
        let session = self.inner.id().0;
        let selector = self.registry.selector(nr, args);
        let queue = executed
            .ok()
            .and_then(|executed| self.call_queue(nr, args, segments, executed));
        event_for_call(session, nr, selector, executed, micros, queue)
    }

    fn event(
        &self,
        request: SessionRequest<&[u8]>,
        reply: &Result<SessionReply<Vec<u8>>, CallError>,
        micros: u128,
    ) -> Event {
        let session = self.inner.id().0;
        let errno = reply.as_ref().err().map(|error| error.errno().get());
        let request = match request {
            SessionRequest::Call {
                nr, args, segments, ..
            } => {
                let unexpected = CallError::Refused(Errno::EIO);
                let executed = match reply {
                    Ok(SessionReply::Executed(executed)) => Ok(executed),
                    Err(error) => Err(error),
                    Ok(_) => Err(&unexpected),
                };
                return self.call_event(nr, args, segments, executed, micros);
            }
            SessionRequest::Read(range) => Requested::Read {
                bytes: of_range(range),
            },
            SessionRequest::Write(changes) => {
                let ranges = changes.iter().map(|change| ObjectBytes {
                    object: change.object.get(),
                    offset: change.offset,
                    len: change.bytes.len() as u64,
                });
                Requested::Write {
                    bytes: ranges.collect(),
                }
            }
            SessionRequest::ReadChanged(ranges) => Requested::ReadChanged {
                bytes: ranges.iter().map(of_range).collect(),
            },
            SessionRequest::Watch(_) => Requested::Watch,
            SessionRequest::WatchQueue(_) => Requested::WatchQueue,
            SessionRequest::WatchFile(_) => Requested::WatchFile,
            SessionRequest::CancelWatch { .. } => Requested::CancelWatch,
            SessionRequest::Export(object) => Requested::Export {
                object: object.get(),
            },
            SessionRequest::Import(export) => Requested::Import { export: export.0 },
            SessionRequest::ExportTimeline => Requested::ExportTimeline,
            SessionRequest::SignalTimeline {
                timeline, point, ..
            } => Requested::SignalTimeline {
                timeline: timeline.get(),
                point,
            },
            SessionRequest::WatchTimeline { timeline, point } => Requested::WatchTimeline {
                timeline: timeline.get(),
                point,
            },
            SessionRequest::DefaultBindQueue(vm) => Requested::DefaultBindQueue { vm },
        };
        let replied = match reply {
            Ok(SessionReply::Bytes(bytes) | SessionReply::Changes(bytes)) => {
                Some(bytes.len() as u64)
            }
            _ => None,
        };
        Event::Request {
            session,
            request,
            errno,
            replied,
            micros,
        }
    }
}

impl<S: Session + ?Sized, R: Registry> LoggedSession<S, R> {
    fn call_queue(
        &self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
        executed: &Executed<Vec<u8>>,
    ) -> Option<CallQueue> {
        if executed.called.result.is_err() {
            return None;
        }
        QueueWalk::of(&self.registry, nr, args, segments, &executed.called.args)
    }
}

struct QueueWalk<'a> {
    sent: Segments<'a>,
    returned: Counterpart<'a>,
    names_queue: bool,
    created: Option<u32>,
    engine: Option<EngineClass>,
    submitted: Option<u32>,
}

impl QueueWalk<'_> {
    fn of(
        registry: &impl Registry,
        nr: u32,
        args: &[u8],
        segments: &[u8],
        returned: &[u8],
    ) -> Option<CallQueue> {
        let walk = registry.ioctl::<QueueWalk<'_>>(nr)?;
        let (mut segments, mut returned) = (segments.to_vec(), returned.to_vec());
        let mut queues = QueueWalk {
            sent: Segments::new(&mut segments),
            returned: Counterpart::new(&mut returned),
            names_queue: false,
            created: None,
            engine: None,
            submitted: None,
        };
        let walked = walk.walk(&mut args.to_vec(), &mut queues);
        if !queues.names_queue {
            return None;
        }
        Some(match (walked, queues) {
            (
                Ok(()),
                QueueWalk {
                    created: Some(id),
                    engine: Some(engine),
                    ..
                },
            ) => CallQueue::Created { id, engine },
            (
                Ok(()),
                QueueWalk {
                    created: None,
                    submitted: Some(id),
                    ..
                },
            ) => CallQueue::Submitted { id },
            _ => CallQueue::Unread,
        })
    }
}

impl<'a> SentSegments<'a> for QueueWalk<'a> {
    fn next_segment(&mut self) -> Result<&'a mut [u8], WireError> {
        self.sent.next().ok_or(WireError::Truncated)?
    }

    fn not_structs() -> WireError {
        WireError::Malformed
    }
}

impl Visitor for QueueWalk<'_> {
    type Error = WireError;

    fn args<W: Walk>(&mut self, s: &mut W::Struct) -> Result<(), WireError> {
        self.returned.place(s);
        W::walk(s, self)
    }

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), WireError> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), WireError> {
        Ok(())
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), WireError> {
        Ok(())
    }

    fn blob(&mut self, _: &mut u64, len: u32, dir: Dir) -> Result<(), WireError> {
        sent::blob(self, len, dir)
    }

    fn array<W: Walk>(&mut self, _: &mut u64, count: u32, dir: Dir) -> Result<(), WireError> {
        sent::array::<W, _>(self, count, dir)
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, count: u32) -> Result<(), WireError> {
        sent::pointers::<W, _>(self, count)
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), WireError> {
        sent::chain(self)
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        SyncArray { count, .. }: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), WireError> {
        sent::syncs(self, *count).map(drop)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), WireError> {
        sent::syncs(self, *waits.count).map(drop)?;
        sent::syncs(self, *signals.count).map(drop)
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), WireError> {
        sent::record_list::<R, _>(self, *count, work)
    }

    fn queue(&mut self, queue: u32, _: Errno) -> Result<Option<Queue>, WireError> {
        self.names_queue = true;
        self.submitted = Some(queue);
        Ok(None)
    }

    fn placement(&mut self, class: EngineClass) -> Result<(), WireError> {
        self.engine = self.engine.or(Some(class));
        Ok(())
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), WireError> {
        if let Name::NewQueue { .. } = name {
            self.names_queue = true;
            self.created = self.returned.get(field);
        }
        Ok(())
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), WireError> {
        Err(WireError::Malformed)
    }
}

fn of_range(range: Range) -> ObjectBytes {
    ObjectBytes {
        object: range.object.get(),
        offset: range.offset,
        len: range.len.into(),
    }
}

impl<S: Session + ?Sized, R> Drop for LoggedSession<S, R> {
    fn drop(&mut self) {
        let session = self.inner.id().0;
        self.log.write(Event::SessionClosed { session });
    }
}

#[cfg(test)]
mod tests;
