// SPDX-License-Identifier: GPL-3.0-only

use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::panic::{self, AssertUnwindSafe};
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use ftlproxy_executor::{CallError, Events, Executor, Session, SessionGroup, discard_events};
use ftlproxy_log::{Event, Log, LogFile, Record};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::SessionOpen;
use ftlproxy_wire::session::{
    ChangeList, Compare, Executed, ExportId, ObjectId, Range, SessionEvent, SessionReply,
    SessionRequest, Watch, WatchId,
};
use ftlproxy_wire::{
    Called, CharacterMinors, ClientToken, DeviceIdentity, DrmVersion, Errno, Health,
    PciConfigHeader, Reply, RequestId, SessionFile, SessionId,
};
use tokio::io::AsyncWriteExt;
use tokio::runtime::Builder;

use crate::stream::read_frame;
use crate::{Address, Listener, Remote, Server, Shutdown, ShutdownHandle};

mod parallel;
mod served;

const ECHOED: u32 = 0;
const REFUSED: u32 = 1;
const BREAKS: u32 = 2;
const WAITS_AT_BARRIER: u32 = 3;
const WAITS_AT_BARRIER_TWICE: u32 = 4;
const NO_ARGS: &[u8] = &[];
const NO_SEGMENTS: &[u8] = &[];
const OBJECT: ObjectId = ObjectId(NonZeroU32::MIN);
const OBJECT_LEN: usize = 16;

fn identity() -> DeviceIdentity<Vec<u8>> {
    DeviceIdentity {
        pci_config: PciConfigHeader(std::array::from_fn(|index| u8::try_from(index).unwrap())),
        drm: DrmVersion {
            major: 1,
            minor: 2,
            patch: 3,
            name: b"stand-in".to_vec(),
            date: b"0".to_vec(),
            desc: b"A stand-in for a device".to_vec(),
        },
        character_minors: CharacterMinors::from_minors([]),
    }
}

#[derive(Default)]
pub(crate) struct StandInExecutor {
    opened: AtomicU32,
    files: Arc<Mutex<Vec<(SessionGroup, SessionFile)>>>,
    identified: Arc<Mutex<u32>>,
    dropped: Arc<AtomicBool>,
    exports: Arc<AtomicU32>,
    released: Mutex<Vec<mpsc::Sender<ExportId>>>,
    health_barrier: Option<Arc<Barrier>>,
    call_barrier: Option<Arc<Barrier>>,
    barrier_cycles: Arc<Mutex<u32>>,
}

fn meet(barrier: &Barrier, cycles: &Mutex<u32>) {
    if barrier.wait().is_leader() {
        *lock(cycles) += 1;
    }
}

impl StandInExecutor {
    fn releases(&self) -> mpsc::Receiver<ExportId> {
        let (sender, released) = mpsc::channel();
        lock(&self.released).push(sender);
        released
    }
}

impl Executor for StandInExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        *lock(&self.identified) += 1;
        Ok(identity())
    }

    fn open(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        lock(&self.files).push((group, file));
        Ok(Box::new(StandInSession {
            id: SessionId(self.opened.fetch_add(1, Ordering::Relaxed) + 1),
            events,
            object: [0; OBJECT_LEN],
            dropped: self.dropped.clone(),
            exports: self.exports.clone(),
            call_barrier: self.call_barrier.clone(),
            barrier_cycles: self.barrier_cycles.clone(),
        }))
    }

    fn health(&self) -> Health {
        if let Some(barrier) = &self.health_barrier {
            meet(barrier, &self.barrier_cycles);
        }
        Health::Ok
    }

    fn replies(&self) -> bool {
        true
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        for released in lock(&self.released).iter() {
            released.send(export).unwrap();
        }
        Ok(())
    }

    fn display_files(&self) -> Option<&dyn ftlproxy_executor::DisplayFiles> {
        None
    }
}

struct StandInSession {
    id: SessionId,
    events: Events,
    object: [u8; OBJECT_LEN],
    dropped: Arc<AtomicBool>,
    exports: Arc<AtomicU32>,
    call_barrier: Option<Arc<Barrier>>,
    barrier_cycles: Arc<Mutex<u32>>,
}

impl StandInSession {
    fn bytes(&mut self, object: ObjectId, offset: u64, len: usize) -> Result<&mut [u8], CallError> {
        if object != OBJECT {
            return Err(Errno::ENOENT.into());
        }
        let start = usize::try_from(offset).unwrap();
        Ok(&mut self.object[start..start + len])
    }
}

impl Session for StandInSession {
    fn id(&self) -> SessionId {
        self.id
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        match request {
            SessionRequest::Call { nr: REFUSED, .. } => Err(Errno::EINVAL.into()),
            SessionRequest::Call { nr: BREAKS, .. } => panic!("the stand-in breaks"),
            SessionRequest::Call {
                nr, args, segments, ..
            } => {
                let meetings = match nr {
                    WAITS_AT_BARRIER => 1,
                    WAITS_AT_BARRIER_TWICE => 2,
                    _ => 0,
                };
                if meetings > 0 {
                    let barrier = self.call_barrier.as_ref().ok_or(Errno::EINVAL)?;
                    for _ in 0..meetings {
                        meet(barrier, &self.barrier_cycles);
                    }
                }
                let called = Called {
                    result: Ok(segments.to_vec()),
                    args: args.to_vec(),
                };
                Ok(SessionReply::Executed(Executed {
                    called,
                    fence: None,
                    banned_queue: None,
                }))
            }
            SessionRequest::Write(changes) => {
                for change in changes.iter() {
                    self.bytes(change.object, change.offset, change.bytes.len())?
                        .copy_from_slice(change.bytes);
                }
                Ok(SessionReply::Done)
            }
            SessionRequest::Read(range) => {
                let len = usize::try_from(range.len).unwrap();
                let bytes = self.bytes(range.object, range.offset, len)?;
                Ok(SessionReply::Bytes(bytes.to_vec()))
            }
            SessionRequest::Watch(watch) => {
                (self.events)(SessionEvent::WatchFired {
                    watch: watch.watch,
                    result: Ok(()),
                });
                Ok(SessionReply::Done)
            }
            SessionRequest::Export(OBJECT) => {
                let export = self.exports.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(SessionReply::Exported(ExportId(export)))
            }
            SessionRequest::Import(_) => Ok(SessionReply::Imported(OBJECT)),
            _ => Err(Errno::EOPNOTSUPP.into()),
        }
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

impl Drop for StandInSession {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

fn watch(id: u32) -> Watch {
    Watch {
        watch: WatchId(id),
        object: OBJECT,
        offset: 0,
        value: 0,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: None,
    }
}

fn loopback_tcp() -> Listener {
    Listener::tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap()
}

fn log_of_serving(
    executor: StandInExecutor,
    listeners: &[Listener],
    test: impl FnOnce(&[Address], &ShutdownHandle),
) -> Vec<Event> {
    let dir = tempfile::tempdir().unwrap();
    let file = LogFile::create(dir.path(), "test-host").unwrap();
    let addresses: Vec<Address> = listeners.iter().map(Listener::address).collect();
    let server = Server::new(Arc::new(executor), 7, file.log().clone());
    let (shutdown, handle) = Shutdown::on_request();
    thread::scope(|scope| {
        let listening = server.listen(listeners).unwrap();
        let serving = scope.spawn(move || listening.serve(shutdown));
        let tested = panic::catch_unwind(AssertUnwindSafe(|| test(&addresses, &handle)));
        handle.request();
        serving.join().unwrap().unwrap();
        tested.unwrap_or_else(|panic| panic::resume_unwind(panic));
    });
    Log::read(file.path())
        .unwrap()
        .into_iter()
        .map(|record: Record| record.event)
        .collect()
}

fn log_of_host_service(executor: StandInExecutor, test: impl FnOnce(Address)) -> Vec<Event> {
    log_of_serving(
        executor,
        slice::from_ref(&loopback_tcp()),
        |addresses, _| {
            test(addresses[0].clone());
        },
    )
}

fn with_host_service(executor: StandInExecutor, test: impl FnOnce(Address)) {
    drop(log_of_host_service(executor, test));
}

fn on_threads(count: usize, run: impl Fn(usize) + Sync) {
    thread::scope(|scope| {
        let threads: Vec<_> = (0..count)
            .map(|index| {
                let run = &run;
                scope.spawn(move || run(index))
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    });
}

fn open_sessions(remote: &Remote) -> u32 {
    remote.status().unwrap().sessions
}

#[test]
fn the_remote_executor_runs_calls_on_the_host_service() {
    let mut id = SessionId(0);
    let events = log_of_host_service(StandInExecutor::default(), |address| {
        let remote = Remote::connect(address).unwrap();
        assert_eq!(remote.identity().unwrap(), identity());
        let status = remote.status().unwrap();
        assert_eq!((status.version, status.health), (7, Health::Ok));

        let mut session = remote
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        assert_eq!(open_sessions(&remote), 1);
        let (args, segments) = ([1, 2], [3, 4, 5]);
        let echoed = Executed {
            called: Called {
                result: Ok(segments.to_vec()),
                args: args.to_vec(),
            },
            fence: None,
            banned_queue: None,
        };
        assert_eq!(session.call(ECHOED, &args, &segments).unwrap(), echoed);
        assert!(matches!(
            session.call(REFUSED, NO_ARGS, NO_SEGMENTS),
            Err(CallError::Refused(Errno::EINVAL))
        ));
        id = session.id();
        drop(session);
        assert_eq!(open_sessions(&remote), 0);
    });
    assert!(
        matches!(
            events[..],
            [
                Event::ControlStream { .. },
                Event::SessionStream { session, .. },
            ] if session == id.0
        ),
        "{events:?}"
    );
}

#[test]
fn the_remote_executor_asks_the_host_service_for_the_identity_once_when_it_connects() {
    let executor = StandInExecutor::default();
    let identified = executor.identified.clone();
    with_host_service(executor, |address| {
        let remote = Remote::connect(address).unwrap();
        assert_eq!(remote.identity().unwrap(), identity());
        assert_eq!(remote.identity().unwrap(), identity());
        assert_eq!(*lock(&identified), 1);
    });
}

#[test]
fn a_remote_session_is_closed_on_the_host_service_once_it_dropped() {
    let executor = StandInExecutor::default();
    let dropped = executor.dropped.clone();
    with_host_service(executor, |address| {
        let remote = Remote::connect(address).unwrap();
        let session = remote
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        assert_eq!(open_sessions(&remote), 1);
        assert!(!dropped.load(Ordering::SeqCst));
        drop(session);
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(open_sessions(&remote), 0);
    });
}

#[test]
fn object_requests_and_their_events_cross_the_session_stream() {
    with_host_service(StandInExecutor::default(), |address| {
        let remote = Remote::connect(address).unwrap();
        let (sender, events) = mpsc::channel();
        let sent: Events = Arc::new(move |event| sender.send(event).unwrap());
        let mut session = remote
            .open(SessionGroup::distinct(), sent, SessionFile::Render)
            .unwrap();
        let mut changes = ChangeList::<Vec<u8>>::new();
        changes.push(OBJECT, 8, &[1, 2, 3]).unwrap();
        let write = SessionRequest::Write(changes.shared());
        assert_eq!(session.run(write).unwrap(), SessionReply::Done);
        let read = Range {
            object: OBJECT,
            offset: 8,
            len: 4,
        };
        assert_eq!(
            session.run(SessionRequest::Read(read)).unwrap(),
            SessionReply::Bytes(vec![1, 2, 3, 0])
        );
        assert_eq!(
            session.run(SessionRequest::Watch(watch(2))).unwrap(),
            SessionReply::Done
        );
        let fired = SessionEvent::WatchFired {
            watch: WatchId(2),
            result: Ok(()),
        };
        assert_eq!(events.recv(), Ok(fired));
        let unknown = Range {
            object: ObjectId::new(OBJECT.get() + 1).unwrap(),
            ..read
        };
        assert!(matches!(
            session.run(SessionRequest::Read(unknown)),
            Err(CallError::Refused(Errno::ENOENT))
        ));
    });
}

#[test]
fn a_handler_of_events_may_run_requests_of_its_session() {
    with_host_service(StandInExecutor::default(), |address| {
        let remote = Remote::connect(address).unwrap();
        let shared: Arc<Mutex<Option<Box<dyn Session>>>> = Arc::default();
        let (sender, reads) = mpsc::channel();
        let handler = shared.clone();
        let read = Range {
            object: OBJECT,
            offset: 0,
            len: 2,
        };
        let sink: Events = Arc::new(move |_| {
            let mut session = lock(&handler);
            let session = session.as_mut().expect("the session");
            sender
                .send(session.run(SessionRequest::Read(read)))
                .unwrap();
        });
        let session = remote
            .open(SessionGroup::distinct(), sink, SessionFile::Render)
            .unwrap();
        let mut held = lock(&shared);
        let session = held.insert(session);
        assert_eq!(
            session.run(SessionRequest::Watch(watch(1))).unwrap(),
            SessionReply::Done
        );
        drop(held);
        assert_eq!(
            reads.recv().unwrap().unwrap(),
            SessionReply::Bytes(vec![0, 0])
        );
        drop(lock(&shared).take());
    });
}

#[test]
fn a_handler_of_events_may_drop_its_session() {
    let executor = StandInExecutor::default();
    let dropped = executor.dropped.clone();
    with_host_service(executor, |address| {
        let remote = Remote::connect(address).unwrap();
        let (hand_over, handed) = mpsc::channel::<Box<dyn Session>>();
        let handed = Mutex::new(handed);
        let (closing, closed) = mpsc::channel();
        let handler: Events = Arc::new(move |_| {
            drop(lock(&handed).recv().unwrap());
            closing.send(()).unwrap();
        });
        let mut session = remote
            .open(SessionGroup::distinct(), handler, SessionFile::Render)
            .unwrap();
        assert_eq!(
            session.run(SessionRequest::Watch(watch(1))).unwrap(),
            SessionReply::Done
        );
        hand_over.send(session).unwrap();
        assert_eq!(closed.recv(), Ok(()));
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(open_sessions(&remote), 0);
    });
}

#[test]
fn a_session_that_breaks_is_lost_alone() {
    let events = log_of_host_service(StandInExecutor::default(), |address| {
        let remote = Remote::connect(address).unwrap();
        let mut broken = remote
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        let mut other = remote
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        assert!(matches!(
            broken.call(BREAKS, NO_ARGS, NO_SEGMENTS),
            Err(CallError::Lost)
        ));
        assert!(
            matches!(
                broken.call(ECHOED, NO_ARGS, NO_SEGMENTS),
                Err(CallError::Lost)
            ),
            "a lost session stays lost"
        );
        assert!(other.call(ECHOED, NO_ARGS, NO_SEGMENTS).is_ok());
        assert!(
            remote
                .open(
                    SessionGroup::distinct(),
                    discard_events(),
                    SessionFile::Render
                )
                .is_ok()
        );
    });
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::ConnectionFailed { .. }))
    );
}

#[test]
fn a_client_alone_imports_and_releases_the_exports_of_its_sessions() {
    with_host_service(StandInExecutor::default(), |address| {
        let exporter = Remote::connect(address.clone()).unwrap();
        let other = Remote::connect(address).unwrap();
        let export = exporter
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap()
            .export(OBJECT)
            .unwrap();
        let mut stranger = other
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        assert!(matches!(
            stranger.import(export),
            Err(CallError::Refused(Errno::ENOENT))
        ));
        assert_eq!(other.release_export(export), Err(Errno::ENOENT));
        let mut importer = exporter
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        assert_eq!(importer.import(export).unwrap(), OBJECT);
        assert_eq!(exporter.release_export(export), Ok(()));
        assert!(matches!(
            importer.import(export),
            Err(CallError::Refused(Errno::ENOENT))
        ));
        assert_eq!(exporter.release_export(export), Err(Errno::ENOENT));
    });
}

#[test]
fn the_exports_of_a_client_are_released_before_its_control_stream_closes() {
    let executor = StandInExecutor::default();
    let released = executor.releases();
    with_host_service(executor, |address| {
        let client = Remote::connect(address).unwrap();
        let mut session = client
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        let exports = [
            session.export(OBJECT).unwrap(),
            session.export(OBJECT).unwrap(),
        ];
        assert_eq!(client.release_export(exports[0]), Ok(()));
        assert_eq!(released.try_recv(), Ok(exports[0]));
        drop(session);
        drop(client);
        assert_eq!(released.try_recv(), Ok(exports[1]));
    });
    let after_serving_ended: Vec<ExportId> = released.iter().collect();
    assert_eq!(after_serving_ended, []);
}

#[test]
fn a_remote_session_opens_on_the_host_file_that_it_names() {
    let executor = StandInExecutor::default();
    let files = executor.files.clone();
    let named = [SessionFile::Character(2), SessionFile::Render];
    with_host_service(executor, |address| {
        let remote = Remote::connect(address).unwrap();
        for file in named {
            assert!(
                remote
                    .open(SessionGroup::distinct(), discard_events(), file)
                    .is_ok()
            );
        }
    });
    let opened: Vec<SessionFile> = lock(&files).iter().map(|&(_, file)| file).collect();
    assert_eq!(opened, named);
}

#[test]
fn the_sessions_of_one_client_form_a_group_apart_from_those_of_another() {
    let executor = StandInExecutor::default();
    let files = executor.files.clone();
    with_host_service(executor, |address| {
        let clients = [Remote::connect(address.clone()), Remote::connect(address)];
        for client in clients.map(Result::unwrap) {
            for file in [SessionFile::Render, SessionFile::Character(0)] {
                let opened = client.open(SessionGroup::distinct(), discard_events(), file);
                assert!(opened.is_ok());
            }
        }
    });
    let groups: Vec<SessionGroup> = lock(&files).iter().map(|&(group, _)| group).collect();
    assert_eq!(groups[0], groups[1], "one client");
    assert_eq!(groups[2], groups[3], "one client");
    assert_ne!(groups[0], groups[2], "two clients");
}

#[test]
fn a_session_stream_needs_the_token_of_an_open_control_stream() {
    with_host_service(StandInExecutor::default(), |address| {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let open = SessionOpen {
            client: ClientToken(0),
            file: SessionFile::Render,
        };
        let id = RequestId(1);
        let mut frame = runtime.block_on(async {
            let mut connection = address.connect().await.unwrap();
            let mut request = Vec::new();
            open.encode(id, &mut request).unwrap();
            connection.writing.write_all(&request).await.unwrap();
            read_frame(&mut connection.reading).await.unwrap().unwrap()
        });
        assert_eq!(
            Reply::decode_for(&mut frame, id),
            Ok(Reply::Failed(Errno::EACCES))
        );
        assert_eq!(open_sessions(&Remote::connect(address).unwrap()), 0);
    });
}
