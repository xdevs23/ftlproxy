// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::num::{NonZeroU32, NonZeroU64};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use ftlproxy_backend::{DisplayConfig, DisplayLimits, Immediate, ServeOptions};
use ftlproxy_backend_test_support::identity;
use ftlproxy_core::drm::{GEM_CLOSE, close_object};
use ftlproxy_display_redeem::{ClientError, RedeemClient};
use ftlproxy_executor::{
    BindCall, CallError, CallOutcome, DeferredBind, DisplayFiles, Events, Executor, InProcess,
    InProcessExecutor, InProcessSession, MemoryBind, MemoryError, MemoryWatch, ObjectFile,
    ObjectFileError, Session, SessionGroup,
};
use ftlproxy_host_driver::page_size;
use ftlproxy_log::{Cause, Event as LogEvent, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency_direct::Direct;
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_XE_GEM_CPU_CACHING_WB, DRM_XE_VM_BIND_OP_MAP, DrmXeDeviceQuery, DrmXeEngineClassInstance,
    DrmXeExec, DrmXeExecQueueCreate, DrmXeExecQueueDestroy, DrmXeGemCreate, DrmXeVmBind,
    DrmXeVmBindOp, DrmXeVmCreate, DrmXeVmDestroy,
};
use ftlproxy_wire::pages::{self, PageRun};
use ftlproxy_wire::segment;
use ftlproxy_wire::session::{
    Executed, ExportId, Fence, ObjectId, QueueId, SessionEvent, SessionReply, SessionRequest,
    SessionVm, TimelineId, Watch, push_change,
};
use ftlproxy_wire::{
    Call, Called, DeviceIdentity, Errno, Event, Health, Loss, Reply, Request, RequestId,
    SessionFile, SessionId, SessionObject,
};
use ftlproxy_xe::nr::{
    DEVICE_QUERY, EXEC, EXEC_QUEUE_CREATE, EXEC_QUEUE_DESTROY, GEM_CREATE, VM_BIND, VM_CREATE,
    VM_DESTROY,
};
use rustix::fs::{MemfdFlags, memfd_create};
use rustix::net::{
    AddressFamily, SocketAddrUnix, SocketFlags, SocketType, bind, listen, socket_with,
};
use vm_memory::{Bytes, GuestAddress};
use zerocopy::{FromBytes, IntoBytes};

use super::backend_channel::Shmem;
use super::{failed, reply, serve_device};
use crate::{no_extensions, xe_vendor};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    BindWaitEntered(usize),
    BindCompleted(usize),
    Unbound,
    VmDestroyed,
    QueueDestroyed,
    SessionDropped,
}

enum BindAction {
    Complete(Result<(), Errno>),
    Panic,
}

struct BindGate {
    id: usize,
    submitted: Sender<()>,
    entered: Sender<()>,
    release: Receiver<BindAction>,
}

struct CallGate {
    entered: Sender<()>,
    release: Receiver<()>,
}

#[derive(Default)]
struct SharedState {
    bind_gates: VecDeque<BindGate>,
    bind_ioctl_errors: VecDeque<Errno>,
    query_gates: VecDeque<CallGate>,
    session_dropped: VecDeque<Sender<SessionId>>,
    steps: Vec<Step>,
    events: Vec<Events>,
    dirty_read: Option<(ObjectId, u64, Vec<u8>)>,
    next_session: u32,
    next_export: u32,
    exports: HashMap<ExportId, Arc<File>>,
}

#[derive(Clone, Default)]
struct DeferredExecutor {
    state: Arc<Mutex<SharedState>>,
}

struct BindHandle {
    submitted: Receiver<()>,
    entered: Receiver<()>,
    release: Sender<BindAction>,
}

struct QueryHandle {
    entered: Receiver<()>,
    release: Sender<()>,
}

impl DeferredExecutor {
    fn push_bind_gate(&self, id: usize) -> BindHandle {
        let (submitted_tx, submitted) = mpsc::channel();
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        lock(&self.state).bind_gates.push_back(BindGate {
            id,
            submitted: submitted_tx,
            entered: entered_tx,
            release: release_rx,
        });
        BindHandle {
            submitted,
            entered,
            release,
        }
    }

    fn push_bind_ioctl_error(&self, errno: Errno) {
        lock(&self.state).bind_ioctl_errors.push_back(errno);
    }

    fn exports_empty(&self) -> bool {
        lock(&self.state).exports.is_empty()
    }

    fn push_query_gate(&self) -> QueryHandle {
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        lock(&self.state).query_gates.push_back(CallGate {
            entered: entered_tx,
            release: release_rx,
        });
        QueryHandle { entered, release }
    }

    fn watch_session_drop(&self) -> Receiver<SessionId> {
        let (tx, rx) = mpsc::channel();
        lock(&self.state).session_dropped.push_back(tx);
        rx
    }

    fn steps(&self) -> Vec<Step> {
        lock(&self.state).steps.clone()
    }

    fn fire_event(&self, session_index: usize, event: SessionEvent) {
        let callback = lock(&self.state).events[session_index].clone();
        callback(event);
    }

    fn set_dirty_read(&self, object: ObjectId, offset: u64, bytes: Vec<u8>) {
        lock(&self.state).dirty_read = Some((object, offset, bytes));
    }

    fn open_session_inner(&self, events: Events) -> DeferredSession {
        let mut state = lock(&self.state);
        state.next_session += 1;
        let id = SessionId(state.next_session);
        state.events.push(events);
        DeferredSession {
            id,
            state: self.state.clone(),
            next_handle: 0,
            next_vm: 0,
            next_queue: 0,
            next_point: 0,
        }
    }
}

impl Executor for DeferredExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(identity())
    }

    fn open(
        &self,
        _: SessionGroup,
        events: Events,
        _: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(self.open_session_inner(events)))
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

impl DisplayFiles for DeferredExecutor {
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

    fn redeem_timeline(&self, _: TimelineId) -> Result<OwnedFd, Errno> {
        Err(Errno::ENOENT)
    }

    fn release_timeline(&self, _: TimelineId) {}
}

impl InProcessExecutor for DeferredExecutor {
    fn open_in_process(
        &self,
        _: SessionGroup,
        events: Events,
        _: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(self.open_session_inner(events)))
    }
}

struct DeferredSession {
    id: SessionId,
    state: Arc<Mutex<SharedState>>,
    next_handle: u32,
    next_vm: u32,
    next_queue: u32,
    next_point: u64,
}

impl DeferredSession {
    fn take_bind_deferred(&self) -> Option<DeferredBind> {
        let gate = lock(&self.state).bind_gates.pop_front()?;
        gate.submitted.send(()).unwrap();
        let state = self.state.clone();
        Some(DeferredBind::new(move || {
            lock(&state).steps.push(Step::BindWaitEntered(gate.id));
            gate.entered.send(()).unwrap();
            match gate.release.recv().unwrap() {
                BindAction::Complete(outcome) => {
                    lock(&state).steps.push(Step::BindCompleted(gate.id));
                    outcome
                }
                BindAction::Panic => panic!("injected deferred bind panic"),
            }
        }))
    }

    fn run_call(&mut self, nr: u32, args: &[u8]) -> CallOutcome {
        let mut out = args.to_vec();
        let mut fence = None;
        let mut deferred_bind = None;
        let mut result = Ok(Vec::new());
        match nr {
            GEM_CREATE => {
                self.next_handle += 1;
                DrmXeGemCreate::mut_from_bytes(&mut out).unwrap().handle = self.next_handle;
            }
            VM_CREATE => {
                self.next_vm += 1;
                DrmXeVmCreate::mut_from_bytes(&mut out).unwrap().vm_id = self.next_vm;
            }
            EXEC_QUEUE_CREATE => {
                self.next_queue += 1;
                DrmXeExecQueueCreate::mut_from_bytes(&mut out)
                    .unwrap()
                    .exec_queue_id = self.next_queue;
            }
            EXEC => {
                let queue = DrmXeExec::ref_from_bytes(&out).unwrap().exec_queue_id;
                self.next_point += 1;
                fence = Some(Fence {
                    queue: QueueId::new(queue).unwrap(),
                    point: NonZeroU64::new(self.next_point).unwrap(),
                });
            }
            VM_BIND => {
                if let Some(errno) = lock(&self.state).bind_ioctl_errors.pop_front() {
                    result = Err(errno);
                } else {
                    deferred_bind = self.take_bind_deferred();
                }
            }
            VM_DESTROY => {
                lock(&self.state).steps.push(Step::VmDestroyed);
            }
            EXEC_QUEUE_DESTROY => {
                lock(&self.state).steps.push(Step::QueueDestroyed);
            }
            DEVICE_QUERY => {
                let gate = lock(&self.state).query_gates.pop_front();
                if let Some(gate) = gate {
                    gate.entered.send(()).unwrap();
                    gate.release.recv().unwrap();
                }
            }
            _ => {}
        }
        let executed = Executed {
            called: Called { result, args: out },
            fence,
            banned_queue: None,
        };
        match deferred_bind {
            Some(bind) => CallOutcome::DeferredBind { executed, bind },
            None => CallOutcome::Ready(executed),
        }
    }
}

impl Drop for DeferredSession {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        state.steps.push(Step::SessionDropped);
        if let Some(dropped) = state.session_dropped.pop_front() {
            dropped.send(self.id).unwrap();
        }
    }
}

impl Session for DeferredSession {
    fn id(&self) -> SessionId {
        self.id
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        match request {
            SessionRequest::Call { nr, args, .. } => match self.run_call(nr, args) {
                CallOutcome::Ready(executed) => Ok(SessionReply::Executed(executed)),
                CallOutcome::DeferredBind { executed, bind } => {
                    bind.wait().map_err(|_| CallError::Lost)?;
                    Ok(SessionReply::Executed(executed))
                }
                CallOutcome::Concurrent(pending) => Ok(SessionReply::Executed(
                    pending.run(&ftlproxy_executor::CancelFlag::new())?,
                )),
            },
            SessionRequest::Write(_) => Ok(SessionReply::Done),
            SessionRequest::Read(range) => Ok(SessionReply::Bytes(vec![0; range.len as usize])),
            SessionRequest::ReadChanged(ranges) => {
                let mut list = Vec::new();
                let dirty = lock(&self.state).dirty_read.take();
                if let Some((dirty_object, offset, bytes)) = dirty {
                    for range in ranges.iter() {
                        if range.object == dirty_object {
                            let len = u32::try_from(bytes.len()).unwrap();
                            push_change(&mut list, range.object, offset, len)
                                .unwrap()
                                .copy_from_slice(&bytes);
                        }
                    }
                }
                Ok(SessionReply::Changes(list))
            }
            SessionRequest::Export(_) => {
                let fd = memfd_create("ftlproxy-deferred-dmabuf", MemfdFlags::CLOEXEC).unwrap();
                let file = File::from(fd);
                file.set_len(page_size().get()).unwrap();
                let mut state = lock(&self.state);
                state.next_export += 1;
                let export = ExportId(state.next_export);
                assert!(state.exports.insert(export, Arc::new(file)).is_none());
                Ok(SessionReply::Exported(export))
            }
            _ => unreachable!("unused request in deferred bind tests"),
        }
    }

    fn call_deferred_bounded(
        &mut self,
        nr: u32,
        args: &[u8],
        _: &[u8],
        _: u32,
    ) -> Result<CallOutcome, CallError> {
        Ok(self.run_call(nr, args))
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

impl InProcess for DeferredSession {
    fn bind_memory(&mut self, _: MemoryBind) -> Result<(), MemoryError> {
        Ok(())
    }

    fn bind_call(&mut self, call: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        match self.bind_call_deferred(call)? {
            CallOutcome::Ready(executed) => Ok(executed),
            CallOutcome::DeferredBind { executed, bind } => {
                bind.wait().map_err(|_| CallError::Lost)?;
                Ok(executed)
            }
            CallOutcome::Concurrent(pending) => pending.run(&ftlproxy_executor::CancelFlag::new()),
        }
    }

    fn bind_call_deferred(&mut self, call: BindCall<'_>) -> Result<CallOutcome, CallError> {
        let (result, deferred_bind) =
            if let Some(errno) = lock(&self.state).bind_ioctl_errors.pop_front() {
                (Err(errno), None)
            } else {
                (Ok(Vec::new()), self.take_bind_deferred())
            };
        let executed = Executed {
            called: Called {
                result,
                args: call.args.to_vec(),
            },
            fence: None,
            banned_queue: None,
        };
        Ok(match deferred_bind {
            Some(bind) => CallOutcome::DeferredBind { executed, bind },
            None => CallOutcome::Ready(executed),
        })
    }

    fn watch_memory(&mut self, _: Watch, _: MemoryWatch) -> Result<(), CallError> {
        Ok(())
    }

    fn unbind(&mut self, _: SessionVm, _: u64, _: u64) -> Result<(), MemoryError> {
        lock(&self.state).steps.push(Step::Unbound);
        Ok(())
    }

    fn object_file(&mut self, _: ObjectId) -> Result<ObjectFile, ObjectFileError> {
        let len = page_size().get();
        let file = tempfile::tempfile().unwrap();
        file.set_len(len).unwrap();
        Ok(ObjectFile {
            file: Arc::new(file),
            offset: 0,
            len,
        })
    }
}

fn serve_direct(
    executor: DeferredExecutor,
    region: Option<NonZeroU64>,
) -> (super::driver::Driver, super::Served) {
    let executor: Arc<dyn InProcessExecutor> = Arc::new(executor);
    serve_device(move |listener, log| {
        let residency = Arc::new(Direct::new(xe_vendor()));
        ftlproxy_backend::serve_in_process(
            executor,
            xe_vendor(),
            residency,
            region,
            listener,
            log,
            Arc::new(Immediate),
        )
    })
}

fn bind_seqpacket(path: &Path) -> OwnedFd {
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

fn serve_direct_with_display(
    executor: DeferredExecutor,
) -> (super::driver::Driver, super::Served, PathBuf) {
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
                    limits: DisplayLimits::default(),
                }),
                hello: Arc::new(Immediate),
            },
        );
        drop(redeem_dir);
        result
    });
    (driver, served, redeem_path)
}

fn serve_mirrored(executor: DeferredExecutor) -> (super::driver::Driver, super::Served) {
    let executor: Arc<dyn Executor> = Arc::new(executor);
    serve_device(move |listener, log| {
        ftlproxy_backend::serve(
            executor,
            xe_vendor(),
            Arc::new(Mirrored),
            None,
            listener,
            log,
            Arc::new(Immediate),
        )
    })
}

fn create_vm(driver: &mut super::driver::Driver, id: u64, session: SessionId) -> u32 {
    let create = DrmXeVmCreate::default();
    let request = Request::Call(Call {
        session,
        nr: VM_CREATE,
        args: create.as_bytes(),
        segments: &[],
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
        panic!("VM_CREATE should succeed");
    };
    DrmXeVmCreate::read_from_bytes(args).unwrap().vm_id
}

fn create_queue(driver: &mut super::driver::Driver, id: u64, session: SessionId, vm: u32) -> u32 {
    let create = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id: vm,
        ..Default::default()
    };
    let mut segments = no_extensions();
    let engine = DrmXeEngineClassInstance::default();
    segment::append(&mut segments, engine.as_bytes()).unwrap();
    let request = Request::Call(Call {
        session,
        nr: EXEC_QUEUE_CREATE,
        args: create.as_bytes(),
        segments: &segments,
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
        panic!("EXEC_QUEUE_CREATE should succeed");
    };
    DrmXeExecQueueCreate::read_from_bytes(args)
        .unwrap()
        .exec_queue_id
}

fn create_guest_object(
    driver: &mut super::driver::Driver,
    id: u64,
    session: SessionId,
    guest_addr: u64,
) -> ObjectId {
    let page = page_size().get();
    let create = DrmXeGemCreate {
        size: page,
        placement: 1,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
        ..Default::default()
    };
    let mut pages_list = Vec::new();
    pages::push(
        &mut pages_list,
        &[PageRun {
            addr: guest_addr,
            len: page,
        }],
    )
    .unwrap();
    let extensions = no_extensions();
    let request = Request::Call(Call {
        session,
        nr: GEM_CREATE,
        args: create.as_bytes(),
        segments: &extensions,
        pages: &pages_list,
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
        panic!("guest GEM_CREATE should succeed");
    };
    let handle = DrmXeGemCreate::read_from_bytes(args).unwrap().handle;
    ObjectId::new(handle).unwrap()
}

fn send_vm_bind(
    driver: &mut super::driver::Driver,
    id: u64,
    session: SessionId,
    vm: u32,
    object: ObjectId,
    addr: u64,
) {
    let mut bind = DrmXeVmBind {
        vm_id: vm,
        num_binds: 1,
        ..Default::default()
    };
    let op: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut bind.anon_1);
    op.op = DRM_XE_VM_BIND_OP_MAP;
    op.obj = object.get();
    op.addr = addr;
    op.range = page_size().get();
    let request = Request::Call(Call {
        session,
        nr: VM_BIND,
        args: bind.as_bytes(),
        segments: &[],
        pages: &[],
    });
    driver.send(id, &request);
}

fn send_exec(driver: &mut super::driver::Driver, id: u64, session: SessionId, queue: u32) {
    let exec = DrmXeExec {
        exec_queue_id: queue,
        num_batch_buffer: 1,
        address: 0x10_0000,
        ..Default::default()
    };
    let request = Request::Call(Call {
        session,
        nr: EXEC,
        args: exec.as_bytes(),
        segments: &[],
        pages: &[],
    });
    driver.send(id, &request);
}

fn send_query(driver: &mut super::driver::Driver, id: u64, session: SessionId) {
    let query = DrmXeDeviceQuery::default();
    let request = Request::Call(Call {
        session,
        nr: DEVICE_QUERY,
        args: query.as_bytes(),
        segments: &[],
        pages: &[],
    });
    driver.send(id, &request);
}

fn send_gem_close(
    driver: &mut super::driver::Driver,
    id: u64,
    session: SessionId,
    object: ObjectId,
) {
    let close = close_object(object);
    let request = Request::Call(Call {
        session,
        nr: GEM_CLOSE,
        args: close.as_bytes(),
        segments: &[],
        pages: &[],
    });
    driver.send(id, &request);
}

fn send_vm_destroy(driver: &mut super::driver::Driver, id: u64, session: SessionId, vm: u32) {
    let destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    let request = Request::Call(Call {
        session,
        nr: VM_DESTROY,
        args: destroy.as_bytes(),
        segments: &[],
        pages: &[],
    });
    driver.send(id, &request);
}

fn send_exec_queue_destroy(
    driver: &mut super::driver::Driver,
    id: u64,
    session: SessionId,
    queue: u32,
) {
    let destroy = DrmXeExecQueueDestroy {
        exec_queue_id: queue,
        ..Default::default()
    };
    let request = Request::Call(Call {
        session,
        nr: EXEC_QUEUE_DESTROY,
        args: destroy.as_bytes(),
        segments: &[],
        pages: &[],
    });
    driver.send(id, &request);
}

fn aligned_page(driver: &mut super::driver::Driver) -> u64 {
    let page = page_size().get();
    let len = u32::try_from(2 * page).unwrap();
    driver.buffer(len).0.next_multiple_of(page)
}

fn decode_reply_id(frame: &mut [u8]) -> (u64, Reply<&mut [u8]>) {
    let (RequestId(id), decoded) = Reply::decode(frame).unwrap();
    (id, decoded)
}

#[test]
fn overlapping_vm_bind_allows_exec_query_and_map_region_on_same_session() {
    let executor = DeferredExecutor::default();
    let bind_gate = executor.push_bind_gate(1);
    let region = NonZeroU64::new(2 * page_size().get());
    let (mut driver, _served) = serve_direct(executor, region);
    let shmem = driver.backend_channel();

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let queue = create_queue(&mut driver, 3, session, vm);
    let host_bo = driver.create_host_object(4, session);
    let guest_page = aligned_page(&mut driver);
    let guest_bo = create_guest_object(&mut driver, 5, session, guest_page);

    send_vm_bind(&mut driver, 10, session, vm, guest_bo, 0x20_0000);
    bind_gate.entered.recv().unwrap();

    send_exec(&mut driver, 11, session, queue);
    let mut exec_frame = driver.used(0);
    assert!(matches!(reply(&mut exec_frame, 11), Reply::Called(_)));

    send_query(&mut driver, 12, session);
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 12), Reply::Called(_)));

    let map_obj = SessionObject {
        session,
        object: host_bo,
    };
    driver.send(13, &Request::MapRegion(map_obj));
    assert!(matches!(shmem.recv().unwrap(), Shmem::Map { .. }));
    let mut map_frame = driver.used(0);
    assert!(matches!(reply(&mut map_frame, 13), Reply::Mapped { .. }));

    bind_gate
        .release
        .send(BindAction::Complete(Ok(())))
        .unwrap();
    let mut bind_frame = driver.used(0);
    assert!(matches!(reply(&mut bind_frame, 10), Reply::Called(_)));
}

#[test]
fn deferred_binds_complete_in_strict_fifo_order() {
    let executor = DeferredExecutor::default();
    let first = executor.push_bind_gate(1);
    let second = executor.push_bind_gate(2);
    let (mut driver, _served) = serve_direct(executor.clone(), None);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let guest_page = aligned_page(&mut driver);
    let guest_bo = create_guest_object(&mut driver, 3, session, guest_page);

    send_vm_bind(&mut driver, 10, session, vm, guest_bo, 0x20_0000);
    first.entered.recv().unwrap();

    send_vm_bind(&mut driver, 11, session, vm, guest_bo, 0x30_0000);
    second.submitted.recv().unwrap();
    send_query(&mut driver, 12, session);
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 12), Reply::Called(_)));

    second.release.send(BindAction::Complete(Ok(()))).unwrap();
    assert!(
        second.entered.try_recv().is_err(),
        "second deferred bind must not begin waiting before first completes"
    );

    first.release.send(BindAction::Complete(Ok(()))).unwrap();
    second.entered.recv().unwrap();

    let mut frame1 = driver.used(0);
    let (id1, reply1) = decode_reply_id(&mut frame1);
    assert_eq!(id1, 10);
    assert!(matches!(reply1, Reply::Called(_)));

    let mut frame2 = driver.used(0);
    let (id2, reply2) = decode_reply_id(&mut frame2);
    assert_eq!(id2, 11);
    assert!(matches!(reply2, Reply::Called(_)));
    assert_eq!(
        executor.steps(),
        [
            Step::BindWaitEntered(1),
            Step::BindCompleted(1),
            Step::BindWaitEntered(2),
            Step::BindCompleted(2),
        ]
    );
}

#[test]
fn failed_deferred_bind_loses_session_and_reports_error() {
    let executor = DeferredExecutor::default();
    let gate = executor.push_bind_gate(1);
    let (mut driver, served) = serve_direct(executor, None);

    let event_buf = driver.buffer(64);
    driver.post(1, &[(event_buf, 64, true)]);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let guest_page = aligned_page(&mut driver);
    let guest_bo = create_guest_object(&mut driver, 3, session, guest_page);

    send_vm_bind(&mut driver, 10, session, vm, guest_bo, 0x20_0000);
    gate.entered.recv().unwrap();
    gate.release
        .send(BindAction::Complete(Err(Errno::EIO)))
        .unwrap();

    let mut bind_frame = driver.used(0);
    assert_eq!(failed(&mut bind_frame, 10), Some(Errno::EIO));

    let mut event_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut event_frame),
        Ok(Event::Lost(Loss::Session {
            session,
            reason: Errno::ECANCELED,
        }))
    );

    let failed_logs = Log::read(&served.log)
        .unwrap()
        .into_iter()
        .filter(|record| matches!(record.event, LogEvent::SessionFailed { .. }))
        .count();
    assert_eq!(failed_logs, 1);
}

#[test]
fn synchronous_vm_bind_refusal_returns_ioctl_error_without_losing_session_or_recording_usage() {
    let executor = DeferredExecutor::default();
    executor.push_bind_ioctl_error(Errno::EINVAL);
    let (mut driver, served) = serve_direct(executor.clone(), None);

    let event_buf = driver.buffer(64);
    driver.post(1, &[(event_buf, 64, true)]);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let guest_page = aligned_page(&mut driver);
    let guest_bo = create_guest_object(&mut driver, 3, session, guest_page);

    send_vm_bind(&mut driver, 10, session, vm, guest_bo, 0x20_0000);
    let mut bind_frame = driver.used(0);
    assert!(matches!(
        reply(&mut bind_frame, 10),
        Reply::Called(Executed {
            called: Called {
                result: Err(Errno::EINVAL),
                ..
            },
            fence: None,
            banned_queue: None,
        })
    ));

    send_query(&mut driver, 11, session);
    let mut query_frame = driver.used(0);
    assert!(matches!(
        reply(&mut query_frame, 11),
        Reply::Called(Executed {
            called: Called { result: Ok(_), .. },
            ..
        })
    ));

    send_gem_close(&mut driver, 12, session, guest_bo);
    let mut close_frame = driver.used(0);
    assert!(matches!(
        reply(&mut close_frame, 12),
        Reply::Called(Executed {
            called: Called { result: Ok(_), .. },
            ..
        })
    ));
    assert_eq!(
        executor.steps(),
        [],
        "refused synchronous VM_BIND must not record usage that triggers unbind on GEM_CLOSE"
    );
    assert_eq!(
        driver.used_count(1),
        0,
        "synchronous VM_BIND refusal must not lose the session"
    );

    let failed_logs = Log::read(&served.log)
        .unwrap()
        .into_iter()
        .filter(|record| matches!(record.event, LogEvent::SessionFailed { .. }))
        .count();
    assert_eq!(failed_logs, 0);
}

#[test]
fn failed_non_userptr_deferred_bind_loses_session() {
    let executor = DeferredExecutor::default();
    let gate = executor.push_bind_gate(1);
    let (mut driver, served) = serve_direct(executor, None);

    let event_buf = driver.buffer(64);
    driver.post(1, &[(event_buf, 64, true)]);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let host_bo = driver.create_host_object(3, session);

    send_vm_bind(&mut driver, 10, session, vm, host_bo, 0x20_0000);
    gate.entered.recv().unwrap();
    gate.release
        .send(BindAction::Complete(Err(Errno::EIO)))
        .unwrap();

    let mut bind_frame = driver.used(0);
    assert_eq!(failed(&mut bind_frame, 10), Some(Errno::EIO));

    let mut event_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut event_frame),
        Ok(Event::Lost(Loss::Session {
            session,
            reason: Errno::ECANCELED,
        }))
    );

    send_query(&mut driver, 11, session);
    let mut query_frame = driver.used(0);
    assert_eq!(failed(&mut query_frame, 11), Some(Errno::ECANCELED));

    let failed_logs = Log::read(&served.log)
        .unwrap()
        .into_iter()
        .filter(|record| {
            matches!(
                record.event,
                LogEvent::SessionFailed {
                    cause: Cause::Refused { errno },
                    ..
                } if errno == Errno::EIO.get()
            )
        })
        .count();
    assert_eq!(failed_logs, 1);
}

#[test]
fn failed_deferred_bind_releases_display_exports() {
    let executor = DeferredExecutor::default();
    let gate = executor.push_bind_gate(1);
    let (mut driver, served, redeem_path) = serve_direct_with_display(executor.clone());

    let event_buf = driver.buffer(64);
    driver.post(1, &[(event_buf, 64, true)]);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let host_bo = driver.create_host_object(3, session);

    send_vm_bind(&mut driver, 10, session, vm, host_bo, 0x20_0000);
    gate.entered.recv().unwrap();

    let mut export_frame = driver.request(
        11,
        &Request::ExportDisplayBuffer {
            object: SessionObject {
                session,
                object: host_bo,
            },
        },
    );
    let Reply::DisplayBufferExported { token, .. } = reply(&mut export_frame, 11) else {
        panic!("display buffer export should succeed while deferred bind is in flight");
    };

    let mut client = RedeemClient::connect(&redeem_path).unwrap();
    let (fd, _) = client.redeem_dmabuf(token).unwrap();
    drop(fd);

    gate.release
        .send(BindAction::Complete(Err(Errno::EIO)))
        .unwrap();

    let mut bind_frame = driver.used(0);
    assert_eq!(failed(&mut bind_frame, 10), Some(Errno::EIO));

    let mut event_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut event_frame),
        Ok(Event::Lost(Loss::Session {
            session,
            reason: Errno::ECANCELED,
        }))
    );

    assert!(
        matches!(
            client.redeem_dmabuf(token),
            Err(ClientError::Remote(Errno::ENOENT))
        ),
        "display export token must be revoked when deferred bind failure loses session"
    );
    assert!(
        executor.exports_empty(),
        "executor display export must be released when deferred bind failure loses session"
    );

    drop(client);
    drop(driver);
    served.serving.join().unwrap().unwrap();
}

#[test]
fn worker_panic_loses_session_and_continues_draining_queued_binds() {
    let executor = DeferredExecutor::default();
    let first = executor.push_bind_gate(1);
    let second = executor.push_bind_gate(2);
    let (mut driver, served) = serve_direct(executor.clone(), None);

    let event_buf = driver.buffer(64);
    driver.post(1, &[(event_buf, 64, true)]);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let guest_page = aligned_page(&mut driver);
    let guest_bo = create_guest_object(&mut driver, 3, session, guest_page);

    send_vm_bind(&mut driver, 10, session, vm, guest_bo, 0x20_0000);
    send_vm_bind(&mut driver, 11, session, vm, guest_bo, 0x30_0000);

    first.entered.recv().unwrap();
    first.release.send(BindAction::Panic).unwrap();

    second.entered.recv().unwrap();
    second.release.send(BindAction::Complete(Ok(()))).unwrap();

    let mut first_frame = driver.used(0);
    assert_eq!(failed(&mut first_frame, 10), Some(Errno::EIO));

    let mut second_frame = driver.used(0);
    let (id2, reply2) = decode_reply_id(&mut second_frame);
    assert_eq!(id2, 11);
    assert!(matches!(reply2, Reply::Called(_)));

    let mut event_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut event_frame),
        Ok(Event::Lost(Loss::Session {
            session,
            reason: Errno::ECANCELED,
        }))
    );

    send_vm_destroy(&mut driver, 12, session, vm);
    let mut destroy_frame = driver.used(0);
    assert_eq!(failed(&mut destroy_frame, 12), Some(Errno::ECANCELED));

    let mut close_frame = driver.request(13, &Request::CloseSession { session });
    assert!(matches!(reply(&mut close_frame, 13), Reply::SessionClosed));

    drop(driver);
    served.serving.join().unwrap().unwrap();

    let panicked = Log::read(&served.log)
        .unwrap()
        .into_iter()
        .filter(|record| {
            matches!(
                record.event,
                LogEvent::SessionFailed {
                    cause: Cause::Panicked,
                    ..
                }
            )
        })
        .count();
    assert_eq!(panicked, 1);
    assert_eq!(
        executor.steps(),
        [
            Step::BindWaitEntered(1),
            Step::BindWaitEntered(2),
            Step::BindCompleted(2),
            Step::SessionDropped,
        ]
    );
}

#[test]
fn guest_ram_gem_close_and_vm_destroy_drain_pending_binds() {
    let executor = DeferredExecutor::default();
    let bind1 = executor.push_bind_gate(1);
    let bind2 = executor.push_bind_gate(2);
    let (mut driver, _served) = serve_direct(executor.clone(), None);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let page1 = aligned_page(&mut driver);
    let bo1 = create_guest_object(&mut driver, 3, session, page1);
    let page2 = aligned_page(&mut driver);
    let bo2 = create_guest_object(&mut driver, 4, session, page2);

    send_vm_bind(&mut driver, 10, session, vm, bo1, 0x20_0000);
    bind1.entered.recv().unwrap();
    send_gem_close(&mut driver, 11, session, bo1);
    bind1.release.send(BindAction::Complete(Ok(()))).unwrap();

    let mut r1 = driver.used(0);
    assert_eq!(decode_reply_id(&mut r1).0, 10);
    let mut r2 = driver.used(0);
    assert_eq!(decode_reply_id(&mut r2).0, 11);

    send_vm_bind(&mut driver, 12, session, vm, bo2, 0x30_0000);
    bind2.entered.recv().unwrap();
    send_vm_destroy(&mut driver, 13, session, vm);
    bind2.release.send(BindAction::Complete(Ok(()))).unwrap();

    let mut r3 = driver.used(0);
    assert_eq!(decode_reply_id(&mut r3).0, 12);
    let mut r4 = driver.used(0);
    assert_eq!(decode_reply_id(&mut r4).0, 13);

    assert_eq!(
        executor.steps(),
        [
            Step::BindWaitEntered(1),
            Step::BindCompleted(1),
            Step::Unbound,
            Step::BindWaitEntered(2),
            Step::BindCompleted(2),
            Step::VmDestroyed,
        ]
    );
}

#[test]
fn exec_queue_destroy_drains_pending_binds() {
    let executor = DeferredExecutor::default();
    let gate = executor.push_bind_gate(1);
    let (mut driver, _served) = serve_direct(executor.clone(), None);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let queue = create_queue(&mut driver, 3, session, vm);
    let page = aligned_page(&mut driver);
    let bo = create_guest_object(&mut driver, 4, session, page);

    send_vm_bind(&mut driver, 10, session, vm, bo, 0x20_0000);
    gate.entered.recv().unwrap();
    send_exec_queue_destroy(&mut driver, 11, session, queue);
    gate.release.send(BindAction::Complete(Ok(()))).unwrap();

    let mut first = driver.used(0);
    assert_eq!(decode_reply_id(&mut first).0, 10);
    let mut second = driver.used(0);
    assert_eq!(decode_reply_id(&mut second).0, 11);

    assert_eq!(
        executor.steps(),
        [
            Step::BindWaitEntered(1),
            Step::BindCompleted(1),
            Step::QueueDestroyed,
        ]
    );
}

#[test]
fn close_session_drains_pending_binds_before_replying() {
    let executor = DeferredExecutor::default();
    let gate = executor.push_bind_gate(1);
    let (mut driver, _served) = serve_direct(executor.clone(), None);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let page = aligned_page(&mut driver);
    let bo = create_guest_object(&mut driver, 3, session, page);

    send_vm_bind(&mut driver, 10, session, vm, bo, 0x20_0000);
    gate.entered.recv().unwrap();
    driver.send(11, &Request::CloseSession { session });
    gate.release.send(BindAction::Complete(Ok(()))).unwrap();

    let mut first = driver.used(0);
    let (id1, reply1) = decode_reply_id(&mut first);
    assert_eq!(id1, 10);
    assert!(matches!(reply1, Reply::Called(_)));

    let mut second = driver.used(0);
    let (id2, reply2) = decode_reply_id(&mut second);
    assert_eq!(id2, 11);
    assert!(matches!(reply2, Reply::SessionClosed));

    assert_eq!(
        executor.steps(),
        [
            Step::BindWaitEntered(1),
            Step::BindCompleted(1),
            Step::SessionDropped,
        ]
    );
}

#[test]
fn generation_reset_with_pending_bind_shuts_down_cleanly() {
    let executor = DeferredExecutor::default();
    let gate = executor.push_bind_gate(1);
    let dropped = executor.watch_session_drop();
    let (mut driver, served) = serve_direct(executor.clone(), None);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let page = aligned_page(&mut driver);
    let bo = create_guest_object(&mut driver, 3, session, page);
    let used_before_bind = driver.used_count(0);

    send_vm_bind(&mut driver, 10, session, vm, bo, 0x20_0000);
    gate.entered.recv().unwrap();

    driver.stop();
    driver.reset();
    gate.release.send(BindAction::Complete(Ok(()))).unwrap();
    assert_eq!(dropped.recv().unwrap(), session);
    assert_eq!(
        driver.used_count(0),
        used_before_bind,
        "stale bind must not reply after gate release on reset generation"
    );

    driver.start_queues();
    let fresh = driver.open(20);
    assert_ne!(fresh, session);
    send_query(&mut driver, 21, fresh);
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 21), Reply::Called(_)));

    drop(driver);
    served.serving.join().unwrap().unwrap();

    assert_eq!(
        executor.steps(),
        [
            Step::BindWaitEntered(1),
            Step::BindCompleted(1),
            Step::SessionDropped,
            Step::SessionDropped,
        ]
    );
}

#[test]
fn direct_fence_signalled_bypasses_blocked_run_session() {
    let executor = DeferredExecutor::default();
    let query_gate = executor.push_query_gate();
    let (mut driver, _served) = serve_direct(executor.clone(), None);

    let event_buf = driver.buffer(64);
    driver.post(1, &[(event_buf, 64, true)]);

    let session = driver.open(1);
    send_query(&mut driver, 2, session);
    query_gate.entered.recv().unwrap();

    let fence = Fence {
        queue: QueueId(NonZeroU32::MIN),
        point: NonZeroU64::new(7).unwrap(),
    };
    executor.fire_event(0, SessionEvent::FenceSignalled(fence));

    let mut event_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut event_frame),
        Ok(Event::FenceSignalled { session, fence }),
        "Direct session must deliver FenceSignalled without waiting for run_session"
    );

    query_gate.release.send(()).unwrap();
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 2), Reply::Called(_)));
}

#[test]
fn mirrored_synced_fence_signalled_routes_through_run_session_for_readback() {
    let executor = DeferredExecutor::default();
    let bind_gate = executor.push_bind_gate(1);
    let query_gate = executor.push_query_gate();
    let (mut driver, _served) = serve_mirrored(executor.clone());

    for _ in 0..4 {
        let event_buf = driver.buffer(64);
        driver.post(1, &[(event_buf, 64, true)]);
    }

    let session = driver.open(1);
    let guest_page = aligned_page(&mut driver);
    let synced_bo = create_guest_object(&mut driver, 2, session, guest_page);
    let vm = create_vm(&mut driver, 3, session);
    send_vm_bind(&mut driver, 4, session, vm, synced_bo, 0x20_0000);
    bind_gate.entered.recv().unwrap();
    bind_gate
        .release
        .send(BindAction::Complete(Ok(())))
        .unwrap();
    let mut bind_frame = driver.used(0);
    assert!(matches!(reply(&mut bind_frame, 4), Reply::Called(_)));
    assert_eq!(
        executor.steps(),
        [Step::BindWaitEntered(1), Step::BindCompleted(1)]
    );

    let queue = create_queue(&mut driver, 5, session, vm);
    send_exec(&mut driver, 6, session, queue);
    let mut exec_frame = driver.used(0);
    let Reply::Called(Executed {
        fence: Some(fence), ..
    }) = reply(&mut exec_frame, 6)
    else {
        panic!("XE_EXEC on mirrored syncobj VM must return a fence");
    };

    let expected = [0xAB; 8];
    executor.set_dirty_read(synced_bo, 0, expected.to_vec());

    send_query(&mut driver, 7, session);
    query_gate.entered.recv().unwrap();

    executor.fire_event(0, SessionEvent::FenceSignalled(fence));
    assert_eq!(
        driver.used_count(1),
        0,
        "Mirrored session with synced resident must not bypass run_session"
    );

    query_gate.release.send(()).unwrap();
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 7), Reply::Called(_)));

    let mut hold_frame = driver.used(1);
    assert_eq!(Event::decode(&mut hold_frame), Ok(Event::Hold(session)));
    let mut ack_frame = driver.request(8, &Request::HoldAck(session));
    assert!(matches!(reply(&mut ack_frame, 8), Reply::Held));

    let mut resume_frame = driver.used(1);
    assert_eq!(Event::decode(&mut resume_frame), Ok(Event::Resume(session)));

    let mut fence_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut fence_frame),
        Ok(Event::FenceSignalled { session, fence })
    );

    let mut read_back = [0u8; 8];
    driver
        .memory
        .read_slice(&mut read_back, GuestAddress(guest_page))
        .unwrap();
    assert_eq!(
        read_back, expected,
        "readback must land in guest RAM before FenceSignalled is delivered"
    );
}

#[test]
fn direct_queue_banned_bypasses_blocked_run_session_in_order_with_fence_signalled() {
    let executor = DeferredExecutor::default();
    let query_gate = executor.push_query_gate();
    let (mut driver, _served) = serve_direct(executor.clone(), None);

    for _ in 0..2 {
        let event_buf = driver.buffer(64);
        driver.post(1, &[(event_buf, 64, true)]);
    }

    let session = driver.open(1);
    send_query(&mut driver, 2, session);
    query_gate.entered.recv().unwrap();

    let queue = QueueId(NonZeroU32::MIN);
    let fence = Fence {
        queue,
        point: NonZeroU64::new(7).unwrap(),
    };
    executor.fire_event(0, SessionEvent::QueueBanned(queue));
    executor.fire_event(0, SessionEvent::FenceSignalled(fence));

    let mut banned_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut banned_frame),
        Ok(Event::QueueBanned { session, queue }),
        "Direct session must deliver QueueBanned directly before FenceSignalled"
    );
    let mut fence_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut fence_frame),
        Ok(Event::FenceSignalled { session, fence }),
        "Direct session must deliver FenceSignalled after QueueBanned"
    );

    query_gate.release.send(()).unwrap();
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 2), Reply::Called(_)));
}

#[test]
fn mirrored_queue_banned_arrives_directly_before_fence_signalled() {
    let executor = DeferredExecutor::default();
    let bind_gate = executor.push_bind_gate(1);
    let query_gate = executor.push_query_gate();
    let (mut driver, _served) = serve_mirrored(executor.clone());

    for _ in 0..5 {
        let event_buf = driver.buffer(64);
        driver.post(1, &[(event_buf, 64, true)]);
    }

    let session = driver.open(1);
    let guest_page = aligned_page(&mut driver);
    let synced_bo = create_guest_object(&mut driver, 2, session, guest_page);
    let vm = create_vm(&mut driver, 3, session);
    send_vm_bind(&mut driver, 4, session, vm, synced_bo, 0x20_0000);
    bind_gate.entered.recv().unwrap();
    bind_gate
        .release
        .send(BindAction::Complete(Ok(())))
        .unwrap();
    let mut bind_frame = driver.used(0);
    assert!(matches!(reply(&mut bind_frame, 4), Reply::Called(_)));

    let queue = create_queue(&mut driver, 5, session, vm);
    send_exec(&mut driver, 6, session, queue);
    let mut exec_frame = driver.used(0);
    let Reply::Called(Executed {
        fence: Some(fence), ..
    }) = reply(&mut exec_frame, 6)
    else {
        panic!("XE_EXEC on mirrored syncobj VM must return a fence");
    };

    executor.set_dirty_read(synced_bo, 0, [0xCD; 8].to_vec());

    send_query(&mut driver, 7, session);
    query_gate.entered.recv().unwrap();

    executor.fire_event(0, SessionEvent::QueueBanned(fence.queue));
    executor.fire_event(0, SessionEvent::FenceSignalled(fence));

    let mut banned_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut banned_frame),
        Ok(Event::QueueBanned {
            session,
            queue: fence.queue,
        }),
        "Mirrored session must deliver QueueBanned directly before FenceSignalled"
    );
    assert_eq!(
        driver.used_count(1),
        1,
        "FenceSignalled must still wait for run_session readback"
    );

    query_gate.release.send(()).unwrap();
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 7), Reply::Called(_)));

    let mut hold_frame = driver.used(1);
    assert_eq!(Event::decode(&mut hold_frame), Ok(Event::Hold(session)));
    let mut ack_frame = driver.request(8, &Request::HoldAck(session));
    assert!(matches!(reply(&mut ack_frame, 8), Reply::Held));

    let mut resume_frame = driver.used(1);
    assert_eq!(Event::decode(&mut resume_frame), Ok(Event::Resume(session)));

    let mut fence_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut fence_frame),
        Ok(Event::FenceSignalled { session, fence })
    );
}

#[test]
fn queue_banned_precedes_fence_signalled_across_needs_session_events_transition() {
    let executor = DeferredExecutor::default();
    let query_gate = executor.push_query_gate();
    let (mut driver, _served) = serve_mirrored(executor.clone());

    for _ in 0..2 {
        let event_buf = driver.buffer(64);
        driver.post(1, &[(event_buf, 64, true)]);
    }

    let session = driver.open(1);
    let guest_page = aligned_page(&mut driver);
    let synced_bo = create_guest_object(&mut driver, 2, session, guest_page);

    send_query(&mut driver, 3, session);
    query_gate.entered.recv().unwrap();
    send_gem_close(&mut driver, 4, session, synced_bo);

    let queue = QueueId(NonZeroU32::MIN);
    let fence = Fence {
        queue,
        point: NonZeroU64::new(1).unwrap(),
    };
    executor.fire_event(0, SessionEvent::QueueBanned(queue));

    query_gate.release.send(()).unwrap();
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 3), Reply::Called(_)));
    let mut close_frame = driver.used(0);
    assert!(matches!(reply(&mut close_frame, 4), Reply::Called(_)));

    executor.fire_event(0, SessionEvent::FenceSignalled(fence));

    let mut banned_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut banned_frame),
        Ok(Event::QueueBanned { session, queue }),
        "QueueBanned must remain strictly ahead of FenceSignalled across true -> false transition"
    );
    let mut fence_frame = driver.used(1);
    assert_eq!(
        Event::decode(&mut fence_frame),
        Ok(Event::FenceSignalled { session, fence })
    );
}
