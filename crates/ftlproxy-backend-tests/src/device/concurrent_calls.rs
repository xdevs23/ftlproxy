// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::os::unix::thread::RawPthread;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Barrier, Mutex};

use ftlproxy_backend::Immediate;
use ftlproxy_backend_test_support::identity;
use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::drm::{GEM_CLOSE, close_object};
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{Completion, Feature, Ioctl, Name, Operation, Registry, Visitor, Walk};
use ftlproxy_executor::{
    BindCall, CallError, CallOutcome, CancelFlag, DisplayFiles, Events, Executor, InProcess,
    InProcessExecutor, InProcessSession, MemoryBind, MemoryError, MemoryWatch, ObjectFile,
    ObjectFileError, PendingCall, Session, SessionGroup,
};
use ftlproxy_host_driver::page_size;
use ftlproxy_log::{Cause, Event as LogEvent, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency_direct::Direct;
use ftlproxy_uapi::{ioc_nr, iowr};
use ftlproxy_uapi_xe::{
    DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN, DrmXeDeviceQuery, DrmXeEngineClassInstance, DrmXeExec,
    DrmXeExecQueueCreate, DrmXeExecQueueDestroy, DrmXeExecQueueGetProperty, DrmXeGemCreate,
    DrmXeVmCreate, DrmXeVmDestroy,
};
use ftlproxy_wire::segment;
use ftlproxy_wire::session::{
    Executed, ExportId, Fence, ObjectId, QueueId, SessionReply, SessionRequest, SessionVm, Watch,
};
use ftlproxy_wire::{
    Call, Called, DeviceIdentity, Errno, Event, Health, Loss, PROTOCOL_VERSION, Reply, Request,
    RequestId, SessionFile, SessionId, SessionObject,
};
use ftlproxy_xe::nr::{
    DEVICE_QUERY, EXEC, EXEC_QUEUE_CREATE, EXEC_QUEUE_DESTROY, EXEC_QUEUE_GET_PROPERTY, GEM_CREATE,
    VM_CREATE, VM_DESTROY,
};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use super::backend_channel::Shmem;
use super::{reply, serve_device};
use crate::{no_extensions, xe_vendor};

const OBJECT_WAIT_CMD: u32 = iowr::<ObjectWaitArgs>(b'd', 0x7f);
const OBJECT_WAIT_NR: u32 = ioc_nr(OBJECT_WAIT_CMD);
const VM_WAIT_CMD: u32 = iowr::<VmWaitArgs>(b'd', 0x7e);
const VM_WAIT_NR: u32 = ioc_nr(VM_WAIT_CMD);

#[repr(C)]
#[derive(Clone, Copy, Default, FromBytes, IntoBytes, KnownLayout, Immutable)]
struct ObjectWaitArgs {
    handle: u32,
    pad: u32,
}

struct ObjectWait;

impl Walk for ObjectWait {
    type Struct = ObjectWaitArgs;

    fn walk<V: Visitor>(s: &mut ObjectWaitArgs, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.handle, Name::Object)?;
        v.reserved(&s.pad)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, FromBytes, IntoBytes, KnownLayout, Immutable)]
struct VmWaitArgs {
    vm_id: u32,
    pad: u32,
}

struct VmWait;

impl Walk for VmWait {
    type Struct = VmWaitArgs;

    fn walk<V: Visitor>(s: &mut VmWaitArgs, v: &mut V) -> Result<(), V::Error> {
        v.names(
            &mut s.vm_id,
            Name::VmAttributes {
                unknown: Errno::ENOENT,
            },
        )?;
        v.reserved(&s.pad)
    }
}

#[derive(Clone, Copy)]
struct TestVendor(ftlproxy_vendors_host::Vendor);

impl Registry for TestVendor {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        if nr == OBJECT_WAIT_NR {
            return Some(Ioctl::new::<ObjectWait, OBJECT_WAIT_CMD>());
        }
        if nr == VM_WAIT_NR {
            return Some(Ioctl::new::<VmWait, VM_WAIT_CMD>());
        }
        self.0.ioctl(nr)
    }

    fn file_vm(&self) -> Option<Completion> {
        self.0.file_vm()
    }

    fn selector(&self, nr: u32, args: &[u8]) -> Option<u32> {
        self.0.selector(nr, args)
    }

    fn operation(&self, nr: u32, args: &[u8]) -> Option<Operation> {
        self.0.operation(nr, args)
    }
}

impl FileRegistry for TestVendor {}

impl Policy for TestVendor {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        self.0.check_use(used)
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        self.0.host_rewrite(operation)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    ConcurrentExited(u64),
    ObjectClosed(ObjectId),
    VmDestroyed(u32),
    QueueDestroyed(u32),
    SessionDropped(SessionId),
}

enum ConcurrentBehavior {
    Barrier {
        barrier: Arc<Barrier>,
        leaders: Arc<AtomicUsize>,
    },
    Gate {
        tag: u64,
        entered: Sender<()>,
        release: Receiver<()>,
    },
    Interruptible {
        tag: u64,
        entered: Sender<()>,
        interrupted: Sender<RawPthread>,
    },
    Panic,
    Immediate,
}

#[derive(Default)]
struct SharedState {
    behaviors: VecDeque<ConcurrentBehavior>,
    steps: Vec<Step>,
    session_dropped: VecDeque<Sender<SessionId>>,
    next_session: u32,
}

#[derive(Clone, Default)]
struct ConcurrentExecutor {
    state: Arc<Mutex<SharedState>>,
}

struct GateHandle {
    entered: Receiver<()>,
    release: Sender<()>,
}

struct InterruptHandle {
    entered: Receiver<()>,
    interrupted: Receiver<RawPthread>,
}

impl ConcurrentExecutor {
    fn push_behavior(&self, behavior: ConcurrentBehavior) {
        lock(&self.state).behaviors.push_back(behavior);
    }

    fn push_gate(&self, tag: u64) -> GateHandle {
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        self.push_behavior(ConcurrentBehavior::Gate {
            tag,
            entered: entered_tx,
            release: release_rx,
        });
        GateHandle { entered, release }
    }

    fn push_interruptible(&self, tag: u64) -> InterruptHandle {
        let (entered_tx, entered) = mpsc::channel();
        let (interrupted_tx, interrupted) = mpsc::channel();
        self.push_behavior(ConcurrentBehavior::Interruptible {
            tag,
            entered: entered_tx,
            interrupted: interrupted_tx,
        });
        InterruptHandle {
            entered,
            interrupted,
        }
    }

    fn watch_session_drop(&self) -> Receiver<SessionId> {
        let (tx, rx) = mpsc::channel();
        lock(&self.state).session_dropped.push_back(tx);
        rx
    }

    fn steps(&self) -> Vec<Step> {
        lock(&self.state).steps.clone()
    }

    fn open_inner(&self) -> ConcurrentSession {
        let mut state = lock(&self.state);
        state.next_session += 1;
        ConcurrentSession {
            id: SessionId(state.next_session),
            state: self.state.clone(),
            next_handle: 0,
            next_vm: 0,
            next_queue: 0,
            next_point: 0,
        }
    }
}

impl Executor for ConcurrentExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(identity())
    }

    fn open(&self, _: SessionGroup, _: Events, _: SessionFile) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(self.open_inner()))
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        true
    }

    fn release_export(&self, _: ExportId) -> Result<(), Errno> {
        Ok(())
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        None
    }
}

impl InProcessExecutor for ConcurrentExecutor {
    fn open_in_process(
        &self,
        _: SessionGroup,
        _: Events,
        _: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(self.open_inner()))
    }
}

struct ConcurrentSession {
    id: SessionId,
    state: Arc<Mutex<SharedState>>,
    next_handle: u32,
    next_vm: u32,
    next_queue: u32,
    next_point: u64,
}

impl Drop for ConcurrentSession {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        state.steps.push(Step::SessionDropped(self.id));
        if let Some(tx) = state.session_dropped.pop_front() {
            tx.send(self.id).unwrap();
        }
    }
}

impl ConcurrentSession {
    fn make_concurrent(&self, args: Vec<u8>) -> CallOutcome {
        let behavior = lock(&self.state)
            .behaviors
            .pop_front()
            .unwrap_or(ConcurrentBehavior::Immediate);
        let state = self.state.clone();
        let ok_executed = |args| {
            Ok(Executed {
                called: Called {
                    result: Ok(Vec::new()),
                    args,
                },
                fence: None,
                banned_queue: None,
            })
        };
        match behavior {
            ConcurrentBehavior::Barrier { barrier, leaders } => {
                CallOutcome::Concurrent(PendingCall::new(
                    move |_| {
                        if barrier.wait().is_leader() {
                            assert_eq!(leaders.fetch_add(1, Ordering::AcqRel), 0);
                        }
                        ok_executed(args)
                    },
                    None,
                    None,
                ))
            }
            ConcurrentBehavior::Gate {
                tag,
                entered,
                release,
            } => CallOutcome::Concurrent(PendingCall::new(
                move |_| {
                    entered.send(()).unwrap();
                    release.recv().unwrap();
                    lock(&state).steps.push(Step::ConcurrentExited(tag));
                    ok_executed(args)
                },
                None,
                None,
            )),
            ConcurrentBehavior::Interruptible {
                tag,
                entered,
                interrupted,
            } => {
                let (wake_tx, wake_rx) = mpsc::channel();
                let wake_tx = Mutex::new(Some(wake_tx));
                let interrupted = Mutex::new(Some(interrupted));
                let on_interrupt = Arc::new(move |tid: RawPthread| {
                    if let Some(tx) = lock(&interrupted).take() {
                        tx.send(tid).unwrap();
                    }
                    if let Some(wake) = lock(&wake_tx).take() {
                        wake.send(()).unwrap();
                    }
                    Ok(())
                });
                CallOutcome::Concurrent(PendingCall::new(
                    move |cancel: &CancelFlag| {
                        entered.send(()).unwrap();
                        wake_rx.recv().unwrap();
                        assert!(
                            cancel.is_cancelled(),
                            "cancel flag must be set before interrupting"
                        );
                        lock(&state).steps.push(Step::ConcurrentExited(tag));
                        Err(CallError::Refused(Errno::ECANCELED))
                    },
                    Some(on_interrupt),
                    None,
                ))
            }
            ConcurrentBehavior::Panic => CallOutcome::Concurrent(PendingCall::new(
                move |_| panic!("injected concurrent call panic"),
                None,
                None,
            )),
            ConcurrentBehavior::Immediate => {
                CallOutcome::Concurrent(PendingCall::new(move |_| ok_executed(args), None, None))
            }
        }
    }
}

impl Session for ConcurrentSession {
    fn id(&self) -> SessionId {
        self.id
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        let SessionRequest::Call {
            nr,
            args,
            segments,
            max_return_segments,
        } = request
        else {
            return Ok(SessionReply::Done);
        };
        match self.call_deferred_bounded(nr, args, segments, max_return_segments)? {
            CallOutcome::Ready(executed) => Ok(SessionReply::Executed(executed)),
            CallOutcome::DeferredBind { executed, bind } => {
                bind.wait().map_err(|_| CallError::Lost)?;
                Ok(SessionReply::Executed(executed))
            }
            CallOutcome::Concurrent(pending) => {
                Ok(SessionReply::Executed(pending.run(&CancelFlag::new())?))
            }
        }
    }

    fn call_deferred_bounded(
        &mut self,
        nr: u32,
        args: &[u8],
        _: &[u8],
        _: u32,
    ) -> Result<CallOutcome, CallError> {
        let mut out = args.to_vec();
        let mut fence = None;
        match nr {
            DEVICE_QUERY | OBJECT_WAIT_NR | VM_WAIT_NR | EXEC_QUEUE_GET_PROPERTY => {
                return Ok(self.make_concurrent(out));
            }
            GEM_CREATE => {
                self.next_handle += 1;
                DrmXeGemCreate::mut_from_bytes(&mut out).unwrap().handle = self.next_handle;
            }
            GEM_CLOSE => {
                let handle = ftlproxy_core::drm::GemCloseArgs::read_from_bytes(&out)
                    .unwrap()
                    .handle;
                lock(&self.state)
                    .steps
                    .push(Step::ObjectClosed(ObjectId::new(handle).unwrap()));
            }
            VM_CREATE => {
                self.next_vm += 1;
                DrmXeVmCreate::mut_from_bytes(&mut out).unwrap().vm_id = self.next_vm;
            }
            VM_DESTROY => {
                let vm_id = DrmXeVmDestroy::read_from_bytes(&out).unwrap().vm_id;
                lock(&self.state).steps.push(Step::VmDestroyed(vm_id));
            }
            EXEC_QUEUE_CREATE => {
                self.next_queue += 1;
                DrmXeExecQueueCreate::mut_from_bytes(&mut out)
                    .unwrap()
                    .exec_queue_id = self.next_queue;
            }
            EXEC_QUEUE_DESTROY => {
                let queue = DrmXeExecQueueDestroy::read_from_bytes(&out)
                    .unwrap()
                    .exec_queue_id;
                lock(&self.state).steps.push(Step::QueueDestroyed(queue));
            }
            EXEC => {
                let queue = DrmXeExec::ref_from_bytes(&out).unwrap().exec_queue_id;
                self.next_point += 1;
                fence = Some(Fence {
                    queue: QueueId::new(queue).unwrap(),
                    point: NonZeroU64::new(self.next_point).unwrap(),
                });
            }
            _ => {}
        }
        Ok(CallOutcome::Ready(Executed {
            called: Called {
                result: Ok(Vec::new()),
                args: out,
            },
            fence,
            banned_queue: None,
        }))
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

impl InProcess for ConcurrentSession {
    fn bind_memory(&mut self, _: MemoryBind) -> Result<(), MemoryError> {
        Ok(())
    }

    fn bind_call(&mut self, _: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        unreachable!("unused in concurrent call tests")
    }

    fn watch_memory(&mut self, _: Watch, _: MemoryWatch) -> Result<(), CallError> {
        Ok(())
    }

    fn unbind(&mut self, _: SessionVm, _: u64, _: u64) -> Result<(), MemoryError> {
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

fn serve_concurrent(
    executor: ConcurrentExecutor,
    region: Option<NonZeroU64>,
) -> (super::driver::Driver, super::Served) {
    let executor: Arc<dyn InProcessExecutor> = Arc::new(executor);
    let vendor = TestVendor(xe_vendor());
    serve_device(move |listener, log| {
        let residency = Arc::new(Direct::new(xe_vendor()));
        ftlproxy_backend::serve_in_process(
            executor,
            vendor,
            residency,
            region,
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
    segment::append(
        &mut segments,
        DrmXeEngineClassInstance::default().as_bytes(),
    )
    .unwrap();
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

fn send_object_wait(
    driver: &mut super::driver::Driver,
    id: u64,
    session: SessionId,
    object: ObjectId,
) {
    let wait = ObjectWaitArgs {
        handle: object.get(),
        pad: 0,
    };
    let request = Request::Call(Call {
        session,
        nr: OBJECT_WAIT_NR,
        args: wait.as_bytes(),
        segments: &[],
        pages: &[],
    });
    driver.send(id, &request);
}

fn send_queue_property(
    driver: &mut super::driver::Driver,
    id: u64,
    session: SessionId,
    queue: u32,
) {
    let prop = DrmXeExecQueueGetProperty {
        exec_queue_id: queue,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        ..Default::default()
    };
    let request = Request::Call(Call {
        session,
        nr: EXEC_QUEUE_GET_PROPERTY,
        args: prop.as_bytes(),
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

fn send_vm_wait(driver: &mut super::driver::Driver, id: u64, session: SessionId, vm: u32) {
    let wait = VmWaitArgs { vm_id: vm, pad: 0 };
    let request = Request::Call(Call {
        session,
        nr: VM_WAIT_NR,
        args: wait.as_bytes(),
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

fn send_queue_destroy(driver: &mut super::driver::Driver, id: u64, session: SessionId, queue: u32) {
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

fn decode_reply_id(frame: &mut [u8]) -> (u64, Reply<&mut [u8]>) {
    let (RequestId(id), decoded) = Reply::decode(frame).unwrap();
    (id, decoded)
}

#[test]
fn two_concurrent_blocking_ioctls_run_in_parallel() {
    let executor = ConcurrentExecutor::default();
    let barrier = Arc::new(Barrier::new(2));
    let leaders = Arc::new(AtomicUsize::new(0));
    executor.push_behavior(ConcurrentBehavior::Barrier {
        barrier: barrier.clone(),
        leaders: leaders.clone(),
    });
    executor.push_behavior(ConcurrentBehavior::Barrier {
        barrier,
        leaders: leaders.clone(),
    });
    let (mut driver, _served) = serve_concurrent(executor, None);

    let session = driver.open(1);
    send_query(&mut driver, 10, session);
    send_query(&mut driver, 11, session);

    let mut first = driver.used(0);
    let (id1, reply1) = decode_reply_id(&mut first);
    assert!(matches!(reply1, Reply::Called(_)));

    let mut second = driver.used(0);
    let (id2, reply2) = decode_reply_id(&mut second);
    assert!(matches!(reply2, Reply::Called(_)));

    let mut ids = [id1, id2];
    ids.sort_unstable();
    assert_eq!(ids, [10, 11]);
    assert_eq!(leaders.load(Ordering::Acquire), 1);
}

#[test]
fn blocked_concurrent_ioctl_does_not_block_exec_create_or_map_region() {
    let executor = ConcurrentExecutor::default();
    let gate = executor.push_gate(1);
    let region = NonZeroU64::new(2 * page_size().get());
    let (mut driver, _served) = serve_concurrent(executor, region);
    let shmem = driver.backend_channel();

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let queue = create_queue(&mut driver, 3, session, vm);

    send_query(&mut driver, 10, session);
    gate.entered.recv().unwrap();

    // GEM_CREATE completes while DEVICE_QUERY is blocked.
    let bo = driver.create_host_object(11, session);

    // XE_EXEC completes while DEVICE_QUERY is blocked.
    let exec = DrmXeExec {
        exec_queue_id: queue,
        num_batch_buffer: 1,
        address: 0x10_0000,
        ..Default::default()
    };
    driver.send(
        12,
        &Request::Call(Call {
            session,
            nr: EXEC,
            args: exec.as_bytes(),
            segments: &[],
            pages: &[],
        }),
    );
    let mut exec_frame = driver.used(0);
    assert!(matches!(reply(&mut exec_frame, 12), Reply::Called(_)));

    // MapRegion completes while DEVICE_QUERY is blocked.
    let map_obj = SessionObject {
        session,
        object: bo,
    };
    driver.send(13, &Request::MapRegion(map_obj));
    assert!(matches!(shmem.recv().unwrap(), Shmem::Map { .. }));
    let mut map_frame = driver.used(0);
    assert!(matches!(reply(&mut map_frame, 13), Reply::Mapped { .. }));

    // Release blocked DEVICE_QUERY.
    gate.release.send(()).unwrap();
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 10), Reply::Called(_)));
}

#[test]
fn gem_close_drains_only_concurrent_calls_referencing_that_object() {
    let executor = ConcurrentExecutor::default();
    let gate = executor.push_gate(1);
    let (mut driver, _served) = serve_concurrent(executor.clone(), None);

    let session = driver.open(1);
    let bo1 = driver.create_host_object(2, session);
    let bo2 = driver.create_host_object(3, session);

    send_object_wait(&mut driver, 10, session, bo1);
    gate.entered.recv().unwrap();

    // Closing unrelated bo2 completes immediately while bo1's wait is still blocked.
    send_gem_close(&mut driver, 11, session, bo2);
    let mut close2_frame = driver.used(0);
    assert!(matches!(reply(&mut close2_frame, 11), Reply::Called(_)));
    assert_eq!(executor.steps(), [Step::ObjectClosed(bo2)]);

    // Closing bo1 drains bo1's in-flight concurrent call first.
    send_gem_close(&mut driver, 12, session, bo1);
    gate.release.send(()).unwrap();

    let mut first = driver.used(0);
    let mut second = driver.used(0);
    let (id1, reply1) = decode_reply_id(&mut first);
    let (id2, reply2) = decode_reply_id(&mut second);
    assert!(matches!(reply1, Reply::Called(_)));
    assert!(matches!(reply2, Reply::Called(_)));
    let mut ids = [id1, id2];
    ids.sort_unstable();
    assert_eq!(ids, [10, 12]);

    assert_eq!(
        executor.steps(),
        [
            Step::ObjectClosed(bo2),
            Step::ConcurrentExited(1),
            Step::ObjectClosed(bo1),
        ]
    );
}

#[test]
fn vm_destroy_drains_only_concurrent_calls_referencing_that_vm() {
    let executor = ConcurrentExecutor::default();
    let gate = executor.push_gate(5);
    let (mut driver, _served) = serve_concurrent(executor.clone(), None);

    let session = driver.open(1);
    let vm1 = create_vm(&mut driver, 2, session);
    let vm2 = create_vm(&mut driver, 3, session);

    send_vm_wait(&mut driver, 10, session, vm1);
    gate.entered.recv().unwrap();

    // Destroying unrelated vm2 completes immediately while vm1's call is still blocked.
    send_vm_destroy(&mut driver, 11, session, vm2);
    let mut destroy2_frame = driver.used(0);
    assert!(matches!(reply(&mut destroy2_frame, 11), Reply::Called(_)));
    assert_eq!(executor.steps(), [Step::VmDestroyed(vm2)]);

    // Destroying vm1 drains vm1's in-flight concurrent call first.
    send_vm_destroy(&mut driver, 12, session, vm1);
    gate.release.send(()).unwrap();

    let mut first = driver.used(0);
    let mut second = driver.used(0);
    let (id1, reply1) = decode_reply_id(&mut first);
    let (id2, reply2) = decode_reply_id(&mut second);
    assert!(matches!(reply1, Reply::Called(_)));
    assert!(matches!(reply2, Reply::Called(_)));
    let mut ids = [id1, id2];
    ids.sort_unstable();
    assert_eq!(ids, [10, 12]);

    assert_eq!(
        executor.steps(),
        [
            Step::VmDestroyed(vm2),
            Step::ConcurrentExited(5),
            Step::VmDestroyed(vm1),
        ]
    );
}

#[test]
fn exec_queue_destroy_drains_only_concurrent_calls_referencing_that_queue() {
    let executor = ConcurrentExecutor::default();
    let gate = executor.push_gate(2);
    let (mut driver, _served) = serve_concurrent(executor.clone(), None);

    let session = driver.open(1);
    let vm = create_vm(&mut driver, 2, session);
    let q1 = create_queue(&mut driver, 3, session, vm);
    let q2 = create_queue(&mut driver, 4, session, vm);

    send_queue_property(&mut driver, 10, session, q1);
    gate.entered.recv().unwrap();

    // Destroying unrelated q2 completes immediately while q1's query is still blocked.
    send_queue_destroy(&mut driver, 11, session, q2);
    let mut destroy2_frame = driver.used(0);
    assert!(matches!(reply(&mut destroy2_frame, 11), Reply::Called(_)));
    assert_eq!(executor.steps(), [Step::QueueDestroyed(q2)]);

    // Destroying q1 drains q1's in-flight concurrent call first.
    send_queue_destroy(&mut driver, 12, session, q1);
    gate.release.send(()).unwrap();

    let mut first = driver.used(0);
    let mut second = driver.used(0);
    let (id1, reply1) = decode_reply_id(&mut first);
    let (id2, reply2) = decode_reply_id(&mut second);
    assert!(matches!(reply1, Reply::Called(_)));
    assert!(matches!(reply2, Reply::Called(_)));
    let mut ids = [id1, id2];
    ids.sort_unstable();
    assert_eq!(ids, [10, 12]);

    assert_eq!(
        executor.steps(),
        [
            Step::QueueDestroyed(q2),
            Step::ConcurrentExited(2),
            Step::QueueDestroyed(q1),
        ]
    );
}

#[test]
fn close_session_cancels_interrupts_and_drains_blocked_concurrent_call() {
    let executor = ConcurrentExecutor::default();
    let handle = executor.push_interruptible(3);
    let dropped = executor.watch_session_drop();
    let (mut driver, _served) = serve_concurrent(executor.clone(), None);

    let session = driver.open(1);
    send_query(&mut driver, 10, session);
    handle.entered.recv().unwrap();

    driver.send(11, &Request::CloseSession { session });
    let tid = handle.interrupted.recv().unwrap();
    assert_ne!(tid, 0, "interrupter must receive the worker pthread id");
    assert_eq!(dropped.recv().unwrap(), session);

    let mut first = driver.used(0);
    let mut second = driver.used(0);
    let (id1, reply1) = decode_reply_id(&mut first);
    let (id2, reply2) = decode_reply_id(&mut second);
    assert_eq!(
        (id1, matches!(reply1, Reply::Failed(Errno::ECANCELED))),
        (10, true)
    );
    assert_eq!((id2, matches!(reply2, Reply::SessionClosed)), (11, true));
    assert_eq!(
        executor.steps(),
        [Step::ConcurrentExited(3), Step::SessionDropped(session)]
    );
}

#[test]
fn generation_reset_cancels_and_drains_in_flight_concurrent_calls() {
    let executor = ConcurrentExecutor::default();
    let handle = executor.push_interruptible(4);
    let dropped = executor.watch_session_drop();
    let (mut driver, _served) = serve_concurrent(executor.clone(), None);

    let session = driver.open(1);
    send_query(&mut driver, 10, session);
    handle.entered.recv().unwrap();

    let mut hello_frame = driver.request(
        11,
        &Request::Hello {
            version: PROTOCOL_VERSION,
        },
    );
    assert!(matches!(reply(&mut hello_frame, 11), Reply::Identity(_)));

    let tid = handle.interrupted.recv().unwrap();
    assert_ne!(tid, 0);
    assert_eq!(dropped.recv().unwrap(), session);
    assert_eq!(
        executor.steps(),
        [Step::ConcurrentExited(4), Step::SessionDropped(session)]
    );

    // New session on the new generation works cleanly.
    let session2 = driver.open(12);
    send_query(&mut driver, 13, session2);
    let mut query_frame = driver.used(0);
    assert!(matches!(reply(&mut query_frame, 13), Reply::Called(_)));
}

#[test]
fn panic_in_concurrent_call_loses_session_and_other_sessions_continue() {
    let executor = ConcurrentExecutor::default();
    executor.push_behavior(ConcurrentBehavior::Panic);
    executor.push_behavior(ConcurrentBehavior::Immediate);
    let (mut driver, served) = serve_concurrent(executor, None);
    let event_buf = driver.buffer(64);
    driver.post(1, &[(event_buf, 64, true)]);

    let s1 = driver.open(1);
    let s2 = driver.open(2);

    send_query(&mut driver, 10, s1);
    let mut frame = driver.used(0);
    assert!(matches!(reply(&mut frame, 10), Reply::Failed(Errno::EIO)));

    let mut event_frame = driver.used(1);
    let event = Event::decode(&mut event_frame).unwrap();
    assert!(matches!(
        event,
        Event::Lost(Loss::Session { session, .. }) if session == s1
    ));

    // Session 2 keeps using the shared IoPool cleanly.
    send_query(&mut driver, 11, s2);
    let mut s2_frame = driver.used(0);
    assert!(matches!(reply(&mut s2_frame, 11), Reply::Called(_)));

    drop(driver);
    served.serving.join().unwrap().unwrap();
    let records = Log::read(&served.log).unwrap();
    assert!(
        records.iter().any(|record| matches!(
            record.event,
            LogEvent::SessionFailed {
                cause: Cause::Panicked,
                ..
            }
        )),
        "panicking concurrent call must log Cause::Panicked"
    );
}
