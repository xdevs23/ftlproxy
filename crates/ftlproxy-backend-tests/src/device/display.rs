// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ftlproxy_backend::{DisplayConfig, DisplayLimits, Immediate, ServeOptions};
use ftlproxy_backend_test_support::identity;
use ftlproxy_core::drm::{GEM_CLOSE, close_object};
use ftlproxy_display_redeem::{ClientError, RedeemClient};
use ftlproxy_executor::{
    BindCall, CallError, DisplayFiles, Events, Executor, InProcess, InProcessExecutor,
    InProcessSession, MemoryBind, MemoryError, MemoryWatch, ObjectFile, ObjectFileError, Session,
    SessionGroup,
};
use ftlproxy_host_driver::page_size;
use ftlproxy_log::{DisplayKind, Event as LogEvent, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency_direct::Direct;
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{DRM_XE_GEM_CPU_CACHING_WB, DRM_XE_GEM_CPU_CACHING_WC, DrmXeGemCreate};
use ftlproxy_wire::pages::{self, PageRun};
use ftlproxy_wire::session::{
    Executed, ExportId, Fence, ObjectId, QueueId, SessionEvent, SessionReply, SessionRequest,
    SessionVm, TimelineId, Watch,
};
use ftlproxy_wire::{
    Call, Called, DeviceIdentity, DisplayToken, Errno, Event, Health, Reply, Request, SessionFile,
    SessionId, SessionObject,
};
use ftlproxy_xe::nr::GEM_CREATE;
use rustix::fs::{MemfdFlags, memfd_create};
use rustix::net::{
    AddressFamily, SocketAddrUnix, SocketFlags, SocketType, bind, listen, socket_with,
};
use vm_memory::{Bytes, GuestAddress};
use zerocopy::{FromBytes, IntoBytes};

use super::driver::Driver;
use super::fake::gated_executor;
use super::{Served, failed, identity_of, reply, serve, serve_device};
use crate::{no_extensions, xe_vendor};

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedSignal {
    session: SessionId,
    timeline: TimelineId,
    point: u64,
    after: Option<Fence>,
}

struct DisplayFakeState {
    next_export: u32,
    next_timeline: u32,
    objects: HashMap<(SessionId, ObjectId), Arc<File>>,
    exports: HashMap<ExportId, Arc<File>>,
    timelines: HashMap<TimelineId, Arc<File>>,
    signals: Vec<RecordedSignal>,
    watchers: HashMap<TimelineId, Vec<(u64, Events)>>,
    signalled_points: HashMap<TimelineId, Vec<u64>>,
}

impl DisplayFakeState {
    fn new() -> DisplayFakeState {
        DisplayFakeState {
            next_export: 0,
            next_timeline: 0,
            objects: HashMap::new(),
            exports: HashMap::new(),
            timelines: HashMap::new(),
            signals: Vec::new(),
            watchers: HashMap::new(),
            signalled_points: HashMap::new(),
        }
    }
}

struct DisplayFakeExecutor {
    sessions: AtomicU32,
    state: Arc<Mutex<DisplayFakeState>>,
}

impl DisplayFakeExecutor {
    fn new() -> (DisplayFakeExecutor, Arc<Mutex<DisplayFakeState>>) {
        let state = Arc::new(Mutex::new(DisplayFakeState::new()));
        let executor = DisplayFakeExecutor {
            sessions: AtomicU32::new(0),
            state: state.clone(),
        };
        (executor, state)
    }

    fn open_fake_session(&self, events: Events) -> DisplayFakeSession {
        let id = SessionId(self.sessions.fetch_add(1, Ordering::Relaxed) + 1);
        DisplayFakeSession {
            id,
            created: 0,
            events,
            state: self.state.clone(),
        }
    }
}

impl Executor for DisplayFakeExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(identity())
    }

    fn open(
        &self,
        _: SessionGroup,
        events: Events,
        _: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(self.open_fake_session(events)))
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        true
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        lock(&self.state)
            .exports
            .remove(&export)
            .map(drop)
            .ok_or(Errno::ENOENT)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        Some(self)
    }
}

impl InProcessExecutor for DisplayFakeExecutor {
    fn open_in_process(
        &self,
        _: SessionGroup,
        events: Events,
        _: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(self.open_fake_session(events)))
    }
}

impl DisplayFiles for DisplayFakeExecutor {
    fn redeem_buffer(&self, export: ExportId) -> Result<OwnedFd, Errno> {
        let file = lock(&self.state)
            .exports
            .get(&export)
            .cloned()
            .ok_or(Errno::ENOENT)?;
        file.as_fd()
            .try_clone_to_owned()
            .map_err(|error| ftlproxy_executor::errno(&error))
    }

    fn redeem_timeline(&self, timeline: TimelineId) -> Result<OwnedFd, Errno> {
        let file = lock(&self.state)
            .timelines
            .get(&timeline)
            .cloned()
            .ok_or(Errno::ENOENT)?;
        file.as_fd()
            .try_clone_to_owned()
            .map_err(|error| ftlproxy_executor::errno(&error))
    }

    fn release_timeline(&self, timeline: TimelineId) {
        let mut state = lock(&self.state);
        drop(state.timelines.remove(&timeline));
        drop(state.watchers.remove(&timeline));
    }
}

struct DisplayFakeSession {
    id: SessionId,
    created: u32,
    events: Events,
    state: Arc<Mutex<DisplayFakeState>>,
}

impl DisplayFakeSession {
    fn run_signal_timeline(
        &self,
        timeline: TimelineId,
        point: u64,
        after: Option<Fence>,
    ) -> Result<SessionReply<Vec<u8>>, CallError> {
        let to_notify: Vec<Events> = {
            let mut state = lock(&self.state);
            if !state.timelines.contains_key(&timeline) {
                return Err(Errno::ENOENT.into());
            }
            state.signals.push(RecordedSignal {
                session: self.id,
                timeline,
                point,
                after,
            });
            state
                .signalled_points
                .entry(timeline)
                .or_default()
                .push(point);
            let mut ready = Vec::new();
            if let Some(watchers) = state.watchers.get_mut(&timeline) {
                watchers.retain(|(watched, events)| {
                    let matched = if *watched == 0 {
                        point == 0
                    } else {
                        point >= *watched
                    };
                    if matched {
                        ready.push(events.clone());
                        false
                    } else {
                        true
                    }
                });
            }
            ready
        };
        for notify in to_notify {
            notify(SessionEvent::TimelineSignalled { timeline, point });
        }
        Ok(SessionReply::Done)
    }

    fn run_watch_timeline(
        &self,
        timeline: TimelineId,
        point: u64,
    ) -> Result<SessionReply<Vec<u8>>, CallError> {
        let already = {
            let mut state = lock(&self.state);
            if !state.timelines.contains_key(&timeline) {
                return Err(Errno::ENOENT.into());
            }
            let signalled = state.signalled_points.get(&timeline).is_some_and(|points| {
                points
                    .iter()
                    .any(|&p| if point == 0 { p == 0 } else { p >= point })
            });
            if !signalled {
                state
                    .watchers
                    .entry(timeline)
                    .or_default()
                    .push((point, self.events.clone()));
            }
            signalled
        };
        if already {
            (self.events)(SessionEvent::TimelineSignalled { timeline, point });
        }
        Ok(SessionReply::Done)
    }
}

impl Session for DisplayFakeSession {
    fn id(&self) -> SessionId {
        self.id
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        match request {
            SessionRequest::Call {
                nr, args, segments, ..
            } => {
                let mut args = args.to_vec();
                if nr == GEM_CREATE {
                    let create = DrmXeGemCreate::mut_from_bytes(&mut args).unwrap();
                    self.created += 1;
                    create.handle = self.created;
                    let object = ObjectId::new(self.created).unwrap();
                    let fd = memfd_create("ftlproxy-test-dmabuf", MemfdFlags::CLOEXEC).unwrap();
                    let file = File::from(fd);
                    file.set_len(create.size).unwrap();
                    assert!(
                        lock(&self.state)
                            .objects
                            .insert((self.id, object), Arc::new(file))
                            .is_none()
                    );
                }
                Ok(SessionReply::Executed(Executed {
                    called: Called {
                        result: Ok(segments.to_vec()),
                        args,
                    },
                    fence: None,
                    banned_queue: None,
                }))
            }
            SessionRequest::Write(changes) => {
                let state = lock(&self.state);
                for change in changes.iter() {
                    let file = state
                        .objects
                        .get(&(self.id, change.object))
                        .ok_or(Errno::ENOENT)?;
                    let mut cloned = file.try_clone().unwrap();
                    assert_eq!(
                        cloned.seek(SeekFrom::Start(change.offset)).unwrap(),
                        change.offset
                    );
                    cloned.write_all(change.bytes).unwrap();
                }
                Ok(SessionReply::Done)
            }
            SessionRequest::Export(object) => {
                let mut state = lock(&self.state);
                let file = state
                    .objects
                    .get(&(self.id, object))
                    .cloned()
                    .ok_or(Errno::ENOENT)?;
                state.next_export += 1;
                let id = ExportId(state.next_export);
                assert!(state.exports.insert(id, file).is_none());
                Ok(SessionReply::Exported(id))
            }
            SessionRequest::ExportTimeline => {
                let mut state = lock(&self.state);
                state.next_timeline += 1;
                let id = TimelineId::new(state.next_timeline).unwrap();
                let fd = memfd_create("ftlproxy-test-syncobj", MemfdFlags::CLOEXEC).unwrap();
                let mut file = File::from(fd);
                file.write_all(&id.get().to_le_bytes()).unwrap();
                assert!(state.timelines.insert(id, Arc::new(file)).is_none());
                Ok(SessionReply::TimelineExported(id))
            }
            SessionRequest::SignalTimeline {
                timeline,
                point,
                after,
            } => self.run_signal_timeline(timeline, point, after),
            SessionRequest::WatchTimeline { timeline, point } => {
                self.run_watch_timeline(timeline, point)
            }
            _ => Err(Errno::EOPNOTSUPP.into()),
        }
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

impl InProcess for DisplayFakeSession {
    fn bind_memory(&mut self, _: MemoryBind) -> Result<(), MemoryError> {
        unreachable!("no display test binds memory")
    }

    fn bind_call(&mut self, _: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        unreachable!("no display test runs bind_call")
    }

    fn watch_memory(&mut self, _: Watch, _: MemoryWatch) -> Result<(), CallError> {
        unreachable!("no display test watches memory")
    }

    fn unbind(&mut self, _: SessionVm, _: u64, _: u64) -> Result<(), MemoryError> {
        unreachable!("no display test unbinds")
    }

    fn object_file(&mut self, _: ObjectId) -> Result<ObjectFile, ObjectFileError> {
        unreachable!("no display test maps object_file")
    }
}

fn bind_seqpacket(path: &std::path::Path) -> OwnedFd {
    let addr = SocketAddrUnix::new(path).unwrap();
    let socket = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    bind(&socket, &addr).unwrap();
    listen(&socket, -1).unwrap();
    socket
}

fn serve_mirrored_display(
    limits: DisplayLimits,
) -> (Driver, Served, PathBuf, Arc<Mutex<DisplayFakeState>>) {
    let (executor, state) = DisplayFakeExecutor::new();
    let executor: Arc<dyn Executor> = Arc::new(executor);
    let redeem_dir = tempfile::tempdir().unwrap();
    let redeem_path = redeem_dir.path().join("display.sock");
    let redeem_listener = bind_seqpacket(&redeem_path);
    let (driver, served) = serve_device(move |listener, log| {
        let result = ftlproxy_backend::serve_with_options(
            executor,
            xe_vendor(),
            Arc::new(Mirrored),
            listener,
            log,
            ServeOptions {
                region: None,
                display: Some(DisplayConfig {
                    listener: redeem_listener,
                    limits,
                }),
                hello: Arc::new(Immediate),
            },
        );
        drop(redeem_dir);
        result
    });
    (driver, served, redeem_path, state)
}

fn serve_direct_display(
    limits: DisplayLimits,
) -> (Driver, Served, PathBuf, Arc<Mutex<DisplayFakeState>>) {
    let (executor, state) = DisplayFakeExecutor::new();
    let executor: Arc<dyn InProcessExecutor> = Arc::new(executor);
    let redeem_dir = tempfile::tempdir().unwrap();
    let redeem_path = redeem_dir.path().join("display.sock");
    let redeem_listener = bind_seqpacket(&redeem_path);
    let (driver, served) = serve_device(move |listener, log| {
        let residency = Arc::new(Direct::new(xe_vendor()));
        let result = ftlproxy_backend::serve_in_process_with_options(
            executor,
            xe_vendor(),
            residency,
            listener,
            log,
            ServeOptions {
                region: None,
                display: Some(DisplayConfig {
                    listener: redeem_listener,
                    limits,
                }),
                hello: Arc::new(Immediate),
            },
        );
        drop(redeem_dir);
        result
    });
    (driver, served, redeem_path, state)
}

fn create_guest_ram_object(
    driver: &mut Driver,
    id: u64,
    session: SessionId,
    guest_addr: u64,
    size: u64,
) -> ObjectId {
    let create = DrmXeGemCreate {
        size,
        placement: 1,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
        ..Default::default()
    };
    let no_ext = no_extensions();
    let mut page_bytes = Vec::new();
    pages::push(
        &mut page_bytes,
        &[PageRun {
            addr: guest_addr,
            len: size,
        }],
    )
    .unwrap();
    let request = Request::Call(Call {
        session,
        nr: GEM_CREATE,
        args: create.as_bytes(),
        segments: &no_ext,
        pages: &page_bytes,
    });
    let mut frame = driver.request(id, &request);
    let Reply::Called(Executed {
        called: Called {
            result: Ok(_),
            args,
        },
        ..
    }) = reply(&mut frame, id)
    else {
        panic!("guest RAM object creation should succeed");
    };
    let handle = DrmXeGemCreate::read_from_bytes(args).unwrap().handle;
    ObjectId::new(handle).unwrap()
}

fn create_host_object_sized(
    driver: &mut Driver,
    id: u64,
    session: SessionId,
    size: u64,
) -> ObjectId {
    let create = DrmXeGemCreate {
        size,
        placement: 2,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WC) },
        ..Default::default()
    };
    let no_ext = no_extensions();
    let request = Request::Call(Call {
        session,
        nr: GEM_CREATE,
        args: create.as_bytes(),
        segments: &no_ext,
        pages: &[],
    });
    let mut frame = driver.request(id, &request);
    let Reply::Called(Executed {
        called: Called {
            result: Ok(_),
            args,
        },
        ..
    }) = reply(&mut frame, id)
    else {
        panic!("host object creation should succeed");
    };
    let handle = DrmXeGemCreate::read_from_bytes(args).unwrap().handle;
    ObjectId::new(handle).unwrap()
}

fn export_display_buffer(
    driver: &mut Driver,
    id: u64,
    session: SessionId,
    object: ObjectId,
) -> Result<(DisplayToken, u64), Errno> {
    let mut frame = driver.request(
        id,
        &Request::ExportDisplayBuffer {
            object: SessionObject { session, object },
        },
    );
    match reply(&mut frame, id) {
        Reply::DisplayBufferExported { token, size } => Ok((token, size)),
        Reply::Failed(errno) => Err(errno),
        other => panic!("unexpected reply: {other:?}"),
    }
}

fn export_display_timeline(
    driver: &mut Driver,
    id: u64,
    session: SessionId,
) -> Result<DisplayToken, Errno> {
    let mut frame = driver.request(id, &Request::ExportDisplayTimeline { session });
    match reply(&mut frame, id) {
        Reply::DisplayTimelineExported { token } => Ok(token),
        Reply::Failed(errno) => Err(errno),
        other => panic!("unexpected reply: {other:?}"),
    }
}

fn read_all(fd: OwnedFd) -> Vec<u8> {
    let mut file = File::from(fd);
    assert_eq!(file.seek(SeekFrom::Start(0)).unwrap(), 0);
    let mut out = Vec::new();
    let count = file.read_to_end(&mut out).unwrap();
    assert_eq!(count, out.len());
    out
}

#[test]
fn export_display_buffer_redeems_dmabuf_syncs_mirrored_writes_and_logs_redemption() {
    let (mut driver, served, redeem_path, state) = serve_mirrored_display(DisplayLimits::default());
    let session = driver.open(1);
    let size = page_size().get();
    let guest_buf = driver.buffer(u32::try_from(size).unwrap());
    let page_aligned = guest_buf.0.next_multiple_of(size);
    let mut initial = vec![0u8; usize::try_from(size).unwrap()];
    initial[..8].copy_from_slice(b"FRAME001");
    driver
        .memory
        .write_slice(&initial, GuestAddress(page_aligned))
        .unwrap();

    let object = create_guest_ram_object(&mut driver, 2, session, page_aligned, size);
    let (token, exported_size) = export_display_buffer(&mut driver, 3, session, object).unwrap();
    assert!(!token.is_zero());
    assert_eq!(exported_size, size);

    let mut client = RedeemClient::connect(&redeem_path).unwrap();
    let (fd, redeemed_size) = client.redeem_dmabuf(token).unwrap();
    assert_eq!(redeemed_size, size);
    assert_eq!(&read_all(fd)[..8], b"FRAME001");

    // Mutate guest RAM after export, then flush with SyncDisplayBuffer and verify host fd updates.
    driver
        .memory
        .write_slice(b"FRAME002", GuestAddress(page_aligned))
        .unwrap();
    let mut sync_frame = driver.request(4, &Request::SyncDisplayBuffer { session, token });
    assert!(matches!(reply(&mut sync_frame, 4), Reply::Done));

    let (fd_after_sync, _) = client.redeem_dmabuf(token).unwrap();
    assert_eq!(&read_all(fd_after_sync)[..8], b"FRAME002");

    // Wrong-kind redemption (buffer token redeemed as syncobj) returns ENOENT.
    assert!(matches!(
        client.redeem_syncobj(token),
        Err(ClientError::Remote(Errno::ENOENT))
    ));
    // Unknown token returns ENOENT.
    let unknown = DisplayToken([0xAB; 16]);
    assert!(matches!(
        client.redeem_dmabuf(unknown),
        Err(ClientError::Remote(Errno::ENOENT))
    ));

    // Verify structured DisplayRedeemed audit log records exist.
    let log_path = served.log.clone();
    drop(client);
    drop(driver);
    served.serving.join().unwrap().unwrap();
    assert!(lock(&state).exports.is_empty());
    let redeemed: Vec<_> = Log::read(&log_path)
        .unwrap()
        .into_iter()
        .filter_map(|record| match record.event {
            LogEvent::DisplayRedeemed {
                kind,
                pid,
                size,
                errno,
                ..
            } => Some((kind, pid, size, errno)),
            _ => None,
        })
        .collect();
    assert_eq!(
        redeemed,
        [
            (
                DisplayKind::Dmabuf,
                Some(i32::try_from(std::process::id()).unwrap()),
                Some(size),
                None,
            ),
            (
                DisplayKind::Dmabuf,
                Some(i32::try_from(std::process::id()).unwrap()),
                Some(size),
                None,
            ),
            (
                DisplayKind::Syncobj,
                Some(i32::try_from(std::process::id()).unwrap()),
                None,
                Some(Errno::ENOENT.get()),
            ),
            (
                DisplayKind::Dmabuf,
                Some(i32::try_from(std::process::id()).unwrap()),
                None,
                Some(Errno::ENOENT.get()),
            ),
        ]
    );
}

#[test]
fn direct_residency_guest_pages_bo_is_refused_with_eopnotsupp() {
    let (mut driver, served, redeem_path, state) = serve_direct_display(DisplayLimits::default());
    let session = driver.open(1);
    let size = page_size().get();
    let guest_buf = driver.buffer(u32::try_from(size).unwrap());
    let page_aligned = guest_buf.0.next_multiple_of(size);

    let guest_ram_bo = create_guest_ram_object(&mut driver, 2, session, page_aligned, size);
    assert_eq!(
        export_display_buffer(&mut driver, 3, session, guest_ram_bo),
        Err(Errno::EOPNOTSUPP)
    );
    assert!(lock(&state).exports.is_empty());

    // Host-resident BO in Direct mode still exports and redeems cleanly.
    let host_bo = create_host_object_sized(&mut driver, 4, session, size);
    let (token, exported_size) = export_display_buffer(&mut driver, 5, session, host_bo).unwrap();
    assert_eq!(exported_size, size);
    let mut client = RedeemClient::connect(&redeem_path).unwrap();
    let (fd, redeemed_size) = client.redeem_dmabuf(token).unwrap();
    assert_eq!(redeemed_size, size);
    assert_eq!(read_all(fd).len() as u64, size);

    drop(client);
    drop(driver);
    served.serving.join().unwrap().unwrap();
}

#[test]
fn cross_session_isolation_rejects_foreign_tokens() {
    let (mut driver, served, redeem_path, state) = serve_mirrored_display(DisplayLimits::default());
    let session_a = driver.open(1);
    let session_b = driver.open(2);
    let size = page_size().get();

    let bo_a = create_host_object_sized(&mut driver, 3, session_a, size);
    let (buf_token, _) = export_display_buffer(&mut driver, 4, session_a, bo_a).unwrap();
    let timeline_token = export_display_timeline(&mut driver, 5, session_a).unwrap();

    let mut frame = driver.request(
        6,
        &Request::SyncDisplayBuffer {
            session: session_b,
            token: buf_token,
        },
    );
    assert_eq!(failed(&mut frame, 6), Some(Errno::ENOENT));

    let mut frame = driver.request(
        7,
        &Request::SignalDisplayTimeline {
            session: session_b,
            token: timeline_token,
            point: 1,
            after: None,
        },
    );
    assert_eq!(failed(&mut frame, 7), Some(Errno::ENOENT));

    let mut frame = driver.request(
        8,
        &Request::WatchDisplayTimeline {
            session: session_b,
            token: timeline_token,
            point: 1,
        },
    );
    assert_eq!(failed(&mut frame, 8), Some(Errno::ENOENT));

    let mut frame = driver.request(
        9,
        &Request::ReleaseDisplay {
            session: session_b,
            token: buf_token,
        },
    );
    assert_eq!(failed(&mut frame, 9), Some(Errno::ENOENT));

    let mut frame = driver.request(
        10,
        &Request::ReleaseDisplay {
            session: session_b,
            token: timeline_token,
        },
    );
    assert_eq!(failed(&mut frame, 10), Some(Errno::ENOENT));

    // Session A's tokens are still live and redeemable after B's rejected attempts.
    let mut client = RedeemClient::connect(&redeem_path).unwrap();
    assert!(client.redeem_dmabuf(buf_token).is_ok());
    assert!(client.redeem_syncobj(timeline_token).is_ok());
    assert_eq!(lock(&state).exports.len(), 1);
    assert_eq!(lock(&state).timelines.len(), 1);

    drop(client);
    drop(driver);
    served.serving.join().unwrap().unwrap();
}

#[test]
fn resource_caps_enforce_max_exports_and_max_bytes_without_leaking() {
    let size = page_size().get();
    let (mut driver, served, redeem_path, state) = serve_mirrored_display(DisplayLimits {
        max_exports: Some(2),
        max_bytes: Some(size),
    });
    let session = driver.open(1);

    let bo1 = create_host_object_sized(&mut driver, 2, session, size);
    let bo2 = create_host_object_sized(&mut driver, 3, session, size);

    // First buffer succeeds (1 export, `size` bytes).
    let (buf1, _) = export_display_buffer(&mut driver, 4, session, bo1).unwrap();
    // Second buffer exceeds `max_bytes` -> ENOMEM, and executor export is released immediately.
    assert_eq!(
        export_display_buffer(&mut driver, 5, session, bo2),
        Err(Errno::ENOMEM)
    );
    assert_eq!(lock(&state).exports.len(), 1);

    // First timeline succeeds (2 exports total, at `max_exports`).
    let tl1 = export_display_timeline(&mut driver, 6, session).unwrap();
    assert_eq!(lock(&state).timelines.len(), 1);

    // Another timeline exceeds `max_exports` -> ENOSPC, and executor timeline is released.
    assert_eq!(
        export_display_timeline(&mut driver, 7, session),
        Err(Errno::ENOSPC)
    );
    assert_eq!(lock(&state).timelines.len(), 1);

    // Release buf1 -> both export count and byte count drop, allowing bo2 now!
    let mut frame = driver.request(
        8,
        &Request::ReleaseDisplay {
            session,
            token: buf1,
        },
    );
    assert!(matches!(reply(&mut frame, 8), Reply::Done));
    assert!(lock(&state).exports.is_empty());

    let mut client = RedeemClient::connect(&redeem_path).unwrap();
    assert!(matches!(
        client.redeem_dmabuf(buf1),
        Err(ClientError::Remote(Errno::ENOENT))
    ));

    let (buf2, _) = export_display_buffer(&mut driver, 9, session, bo2).unwrap();
    assert!(client.redeem_dmabuf(buf2).is_ok());
    assert!(client.redeem_syncobj(tl1).is_ok());

    // Pending watches are bounded by `max_exports` (2) and deduplicated per (timeline, point).
    for (req_id, point) in [(10, 1), (11, 1), (12, 2)] {
        let mut frame = driver.request(
            req_id,
            &Request::WatchDisplayTimeline {
                session,
                token: tl1,
                point,
            },
        );
        assert!(matches!(reply(&mut frame, req_id), Reply::Done));
    }
    let mut frame = driver.request(
        13,
        &Request::WatchDisplayTimeline {
            session,
            token: tl1,
            point: 3,
        },
    );
    assert_eq!(failed(&mut frame, 13), Some(Errno::ENOSPC));

    // Releasing the timeline frees its watch slots too.
    let mut frame = driver.request(
        14,
        &Request::ReleaseDisplay {
            session,
            token: tl1,
        },
    );
    assert!(matches!(reply(&mut frame, 14), Reply::Done));
    assert!(lock(&state).timelines.is_empty());

    drop(client);
    drop(driver);
    served.serving.join().unwrap().unwrap();
}

#[test]
fn session_close_and_generation_reset_release_all_display_tokens() {
    let (mut driver, served, redeem_path, state) = serve_mirrored_display(DisplayLimits::default());
    let size = page_size().get();
    let session_a = driver.open(1);
    let session_b = driver.open(2);

    let bo_a = create_host_object_sized(&mut driver, 3, session_a, size);
    let (buf_a, _) = export_display_buffer(&mut driver, 4, session_a, bo_a).unwrap();
    let tl_a = export_display_timeline(&mut driver, 5, session_a).unwrap();

    let bo_b = create_host_object_sized(&mut driver, 6, session_b, size);
    let (buf_b, _) = export_display_buffer(&mut driver, 7, session_b, bo_b).unwrap();
    let tl_b = export_display_timeline(&mut driver, 8, session_b).unwrap();

    // Closing session A frees A's tokens while leaving B's intact.
    let mut frame = driver.request(9, &Request::CloseSession { session: session_a });
    assert!(matches!(reply(&mut frame, 9), Reply::SessionClosed));

    let mut client = RedeemClient::connect(&redeem_path).unwrap();
    assert!(matches!(
        client.redeem_dmabuf(buf_a),
        Err(ClientError::Remote(Errno::ENOENT))
    ));
    assert!(matches!(
        client.redeem_syncobj(tl_a),
        Err(ClientError::Remote(Errno::ENOENT))
    ));
    assert!(client.redeem_dmabuf(buf_b).is_ok());
    assert!(client.redeem_syncobj(tl_b).is_ok());
    assert_eq!(lock(&state).exports.len(), 1);
    assert_eq!(lock(&state).timelines.len(), 1);

    // Generation reset via Hello frees B's tokens too.
    let mut frame = driver.request(10, &Request::Hello { version: 1 });
    assert!(identity_of(&mut frame, 10));
    assert!(matches!(
        client.redeem_dmabuf(buf_b),
        Err(ClientError::Remote(Errno::ENOENT))
    ));
    assert!(matches!(
        client.redeem_syncobj(tl_b),
        Err(ClientError::Remote(Errno::ENOENT))
    ));
    assert!(lock(&state).exports.is_empty());
    assert!(lock(&state).timelines.is_empty());

    drop(client);
    drop(driver);
    served.serving.join().unwrap().unwrap();
}

#[test]
fn timeline_export_signal_watch_events_and_syncobj_redemption() {
    let (mut driver, served, redeem_path, state) = serve_mirrored_display(DisplayLimits::default());
    // Post event buffers for DisplayTimelineSignalled events.
    for _ in 0..4 {
        let buf = driver.buffer(64);
        driver.post(1, &[(buf, 64, true)]);
    }

    let present_session = driver.open(1);
    let render_session = driver.open(2);
    let token = export_display_timeline(&mut driver, 3, present_session).unwrap();

    // Redeem syncobj over SOCK_SEQPACKET and verify wrong-kind dmabuf redemption fails.
    let mut client = RedeemClient::connect(&redeem_path).unwrap();
    let syncobj_fd = client.redeem_syncobj(token).unwrap();
    let bytes = read_all(syncobj_fd);
    assert_eq!(bytes, 1u32.to_le_bytes());
    assert!(matches!(
        client.redeem_dmabuf(token),
        Err(ClientError::Remote(Errno::ENOENT))
    ));

    // Watch point 2, then signal with after = None -> emits DisplayTimelineSignalled.
    let mut frame = driver.request(
        4,
        &Request::WatchDisplayTimeline {
            session: present_session,
            token,
            point: 2,
        },
    );
    assert!(matches!(reply(&mut frame, 4), Reply::Done));

    let mut frame = driver.request(
        5,
        &Request::SignalDisplayTimeline {
            session: present_session,
            token,
            point: 2,
            after: None,
        },
    );
    assert!(matches!(reply(&mut frame, 5), Reply::Done));

    let mut event_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut event_frame),
        Ok(Event::DisplayTimelineSignalled {
            session: present_session,
            token,
            point: 2,
        })
    );

    // Watch point 5, then signal with after = Some((render_session, fence)) -> dispatched on
    // render_session's thread and emits DisplayTimelineSignalled owned by present_session!
    let mut frame = driver.request(
        6,
        &Request::WatchDisplayTimeline {
            session: present_session,
            token,
            point: 5,
        },
    );
    assert!(matches!(reply(&mut frame, 6), Reply::Done));

    let render_fence = Fence {
        queue: QueueId(NonZeroU32::new(3).unwrap()),
        point: NonZeroU64::new(9).unwrap(),
    };
    let mut frame = driver.request(
        7,
        &Request::SignalDisplayTimeline {
            session: present_session,
            token,
            point: 5,
            after: Some((render_session, render_fence)),
        },
    );
    assert!(matches!(reply(&mut frame, 7), Reply::Done));

    let mut event_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut event_frame),
        Ok(Event::DisplayTimelineSignalled {
            session: present_session,
            token,
            point: 5,
        })
    );

    let signals = lock(&state).signals.clone();
    assert_eq!(
        signals,
        [
            RecordedSignal {
                session: present_session,
                timeline: TimelineId::new(1).unwrap(),
                point: 2,
                after: None,
            },
            RecordedSignal {
                session: render_session,
                timeline: TimelineId::new(1).unwrap(),
                point: 5,
                after: Some(render_fence),
            },
        ]
    );

    drop(client);
    drop(driver);
    served.serving.join().unwrap().unwrap();
}

#[test]
fn executor_without_display_files_refuses_all_display_requests_with_eopnotsupp() {
    let (executor, _) = gated_executor();
    let (mut driver, served) = serve(executor);
    let session = driver.open(1);
    let token = DisplayToken([1; 16]);
    let object = SessionObject {
        session,
        object: ObjectId::new(1).unwrap(),
    };

    let requests: [Request<&[u8]>; 6] = [
        Request::ExportDisplayBuffer { object },
        Request::SyncDisplayBuffer { session, token },
        Request::ExportDisplayTimeline { session },
        Request::SignalDisplayTimeline {
            session,
            token,
            point: 1,
            after: None,
        },
        Request::WatchDisplayTimeline {
            session,
            token,
            point: 1,
        },
        Request::ReleaseDisplay { session, token },
    ];
    for (index, request) in requests.iter().enumerate() {
        let id = u64::try_from(index + 2).unwrap();
        let mut frame = driver.request(id, request);
        assert_eq!(failed(&mut frame, id), Some(Errno::EOPNOTSUPP));
    }

    drop(driver);
    served.serving.join().unwrap().unwrap();
}

#[test]
fn local_display_executor_without_redemption_socket_refuses_all_display_requests_with_eopnotsupp() {
    let (executor, state) = DisplayFakeExecutor::new();
    let (mut driver, served) = serve(executor);
    let session = driver.open(1);
    let token = DisplayToken([2; 16]);
    let object = SessionObject {
        session,
        object: ObjectId::new(1).unwrap(),
    };

    let requests: [Request<&[u8]>; 6] = [
        Request::ExportDisplayBuffer { object },
        Request::SyncDisplayBuffer { session, token },
        Request::ExportDisplayTimeline { session },
        Request::SignalDisplayTimeline {
            session,
            token,
            point: 1,
            after: None,
        },
        Request::WatchDisplayTimeline {
            session,
            token,
            point: 1,
        },
        Request::ReleaseDisplay { session, token },
    ];
    for (index, request) in requests.iter().enumerate() {
        let id = u64::try_from(index + 2).unwrap();
        let mut frame = driver.request(id, request);
        assert_eq!(failed(&mut frame, id), Some(Errno::EOPNOTSUPP));
    }
    assert!(lock(&state).exports.is_empty());
    assert!(lock(&state).timelines.is_empty());

    drop(driver);
    served.serving.join().unwrap().unwrap();
}

#[test]
fn sync_display_buffer_on_closed_object_returns_enoent() {
    let (mut driver, served, redeem_path, state) = serve_mirrored_display(DisplayLimits::default());
    let session = driver.open(1);
    let size = page_size().get();
    let guest_buf = driver.buffer(u32::try_from(size).unwrap());
    let page_aligned = guest_buf.0.next_multiple_of(size);

    let object = create_guest_ram_object(&mut driver, 2, session, page_aligned, size);
    let (token, _) = export_display_buffer(&mut driver, 3, session, object).unwrap();

    // Close the GEM object in the session while keeping the display export alive.
    let close = close_object(object);
    let mut frame = driver.request(
        4,
        &Request::Call(Call {
            session,
            nr: GEM_CLOSE,
            args: close.as_bytes(),
            segments: &[],
            pages: &[],
        }),
    );
    assert!(matches!(
        reply(&mut frame, 4),
        Reply::Called(Executed {
            called: Called { result: Ok(_), .. },
            ..
        })
    ));

    let mut frame = driver.request(5, &Request::SyncDisplayBuffer { session, token });
    assert_eq!(failed(&mut frame, 5), Some(Errno::ENOENT));

    // The exported dma-buf token itself remains redeemable until ReleaseDisplay.
    let mut client = RedeemClient::connect(&redeem_path).unwrap();
    assert!(client.redeem_dmabuf(token).is_ok());
    assert_eq!(lock(&state).exports.len(), 1);

    drop(client);
    drop(driver);
    served.serving.join().unwrap().unwrap();
}
