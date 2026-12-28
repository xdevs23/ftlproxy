// SPDX-License-Identifier: GPL-3.0-only

//! The objects of a session of a driver whose files each own one implicit VM, which its queues and
//! its binds use without naming it: the stand-in driver.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::Arc;

use ftlproxy_backend_objects::{Bind, Failure, Guest, HoldTimes, Objects, SessionPeers};
use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_core::walk::{Completion, WalkError};
use ftlproxy_executor::{
    BindCall, CallError, Denied, InProcess, InProcessSession, MemoryBind, MemoryChange,
    MemoryError, MemoryWatch, ObjectFile, ObjectFileError, Session,
};
use ftlproxy_file_vm_stand_in::uapi::{
    BatchInfo, GEM_CREATE_HOST, GEM_CREATE_VM_PRIVATE, GemCreate, IOCTL_GEM_CREATE, IOCTL_MESSAGE,
    IOCTL_QUEUE_CREATE, IOCTL_QUEUE_DESTROY, IOCTL_RECORD_SUBMIT, IOCTL_SPLIT_SUBMIT, IOCTL_SUBMIT,
    IOCTL_VA, MESSAGE_REVERSE, Message, QueueCreate, QueueDestroy, RECORD_KIND_BATCH,
    RECORD_KIND_WAIT, RecordSubmit, RecordSubmitIn, RecordSubmitOut, SplitSubmit, Submit,
    SubmitRecord, SyncPoint, VA_OP_MAP, VA_OP_MAP_MEMORY, VA_OP_UNMAP, Va, VaOp,
};
use ftlproxy_file_vm_stand_in::{Refusal, StandIn};
use ftlproxy_residency::Residency;
use ftlproxy_residency_direct::Direct;
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::pages::{self, PageRun};
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::session::{
    Executed, Fence, ObjectId, QueueId, SessionEvent, SessionReply, SessionRequest, SessionVm,
    Watch, push_change,
};
use ftlproxy_wire::{Called, Errno, SessionId};
use vm_memory::{Bytes, GuestAddress, GuestMemoryMmap};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::recorded_requests::RecordedRequests;
use crate::unshared;

const PAGE: u64 = pages::PAGE_SIZE as u64;
const RAM: u64 = 0x10_0000;
const QUEUE: u32 = 3;
const GEM_CLOSE: u32 = ioc_nr(DRM_IOCTL_GEM_CLOSE);

/// A request that reached the session, or the hold of the guest while bytes came back.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Call(u32),
    Bind {
        vm: SessionVm,
        changes: Vec<Change>,
        ops: Vec<VaOp>,
    },
    Unbind(SessionVm, Range<u64>),
    Write(Vec<u32>),
    ReadChanged(Vec<u32>),
    Hold,
    Resume,
}

/// A change of the guest RAM that a VM maps in place.
#[derive(Debug, PartialEq, Eq)]
enum Change {
    /// The address in the VM and the address in this process of a run of pages.
    Map(u64, usize),
    Unmap(Range<u64>),
}

/// The session of the stand-in driver on the host, which creates objects and one queue, runs every
/// bind and submit, and has the bytes that its work changes.
#[derive(Default)]
struct StandInSession {
    seen: RecordedRequests<Seen>,
    objects: u32,
    points: u64,
    changes: HashMap<u32, (u64, Vec<u8>)>,
    record_submit_seq: u64,
}

impl Session for StandInSession {
    fn id(&self) -> SessionId {
        SessionId(1)
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        match request {
            SessionRequest::Call { nr, args, .. } => {
                self.seen.push(Seen::Call(nr));
                Ok(SessionReply::Executed(self.execute(nr, args)))
            }
            SessionRequest::Write(changes) => {
                let objects = changes.iter().map(|change| change.object.get()).collect();
                self.seen.push(Seen::Write(objects));
                Ok(SessionReply::Done)
            }
            SessionRequest::ReadChanged(ranges) => {
                let ranges: Vec<_> = ranges.iter().collect();
                let objects = ranges.iter().map(|range| range.object.get()).collect();
                self.seen.push(Seen::ReadChanged(objects));
                let mut list = Vec::new();
                for range in ranges {
                    if let Some((offset, bytes)) = self.changes.remove(&range.object.get()) {
                        let len = u32::try_from(bytes.len()).unwrap();
                        push_change(&mut list, range.object, offset, len)
                            .unwrap()
                            .copy_from_slice(&bytes);
                    }
                }
                Ok(SessionReply::Changes(list))
            }
            other => panic!("the stand-in tests send no {other:?}"),
        }
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

impl StandInSession {
    fn execute(&mut self, nr: u32, args: &[u8]) -> Executed<Vec<u8>> {
        let mut args = args.to_vec();
        let mut fence = None;
        if nr == ioc_nr(IOCTL_GEM_CREATE) {
            self.objects += 1;
            GemCreate::mut_from_bytes(&mut args).unwrap().handle = self.objects;
        } else if nr == ioc_nr(IOCTL_QUEUE_CREATE) {
            QueueCreate::mut_from_bytes(&mut args).unwrap().queue = QUEUE;
        } else if nr == ioc_nr(IOCTL_SUBMIT) || nr == ioc_nr(IOCTL_SPLIT_SUBMIT) {
            self.points += 1;
            fence = Some(point(self.points));
        } else if nr == ioc_nr(IOCTL_MESSAGE) {
            args[size_of::<Message>()..].reverse();
        } else if nr == ioc_nr(IOCTL_RECORD_SUBMIT) {
            self.points += 1;
            fence = Some(point(self.points));
            let out = RecordSubmitOut {
                seq: self.record_submit_seq,
            };
            args[..size_of::<RecordSubmitOut>()].copy_from_slice(out.as_bytes());
        }
        let called = Called {
            result: Ok(Vec::new()),
            args,
        };
        Executed {
            called,
            fence,
            banned_queue: None,
        }
    }
}

impl InProcess for StandInSession {
    fn bind_memory(&mut self, _: MemoryBind) -> Result<(), MemoryError> {
        unreachable!("the stand-in driver binds memory only through its bind calls")
    }

    fn bind_call(&mut self, call: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        let changes = call.changes.into_iter().map(|change| match change {
            MemoryChange::Map { run, .. } => {
                Change::Map(run.addr, run.memory.as_ptr().addr() + run.offset)
            }
            MemoryChange::Unmap(range) => Change::Unmap(range),
        });
        self.seen.push(Seen::Bind {
            vm: call.vm,
            changes: changes.collect(),
            ops: sent_ops(call.args, call.segments),
        });
        Ok(self.execute(call.nr, call.args))
    }

    fn watch_memory(&mut self, _: Watch, _: MemoryWatch) -> Result<(), CallError> {
        unreachable!("the stand-in tests watch no memory")
    }

    fn unbind(&mut self, vm: SessionVm, addr: u64, len: u64) -> Result<(), MemoryError> {
        self.seen.push(Seen::Unbind(vm, addr..addr + len));
        Ok(())
    }

    fn object_file(&mut self, _: ObjectId) -> Result<ObjectFile, ObjectFileError> {
        unreachable!("the stand-in tests map no object")
    }
}

/// The guest, whose hold while the work of a queue comes back shows in what the session saw.
struct Held(RecordedRequests<Seen>);

impl Guest for Held {
    fn hold(&self) -> Result<(), Errno> {
        self.0.push(Seen::Hold);
        Ok(())
    }

    fn resume(&self, _: HoldTimes) {
        self.0.push(Seen::Resume);
    }
}

struct FileVmSetup {
    objects: Objects<StandIn, dyn InProcessSession>,
    executor: StandInSession,
    memory: GuestMemoryMmap,
}

impl FileVmSetup {
    /// A session whose objects mirror guest RAM on the host and come back as their work changes
    /// them.
    fn mirrored(file_vm: Option<Completion>) -> FileVmSetup {
        FileVmSetup::new(file_vm, Arc::new(Mirrored), None)
    }

    /// A session whose binds map guest RAM in place.
    fn direct(file_vm: Option<Completion>) -> FileVmSetup {
        let direct = Arc::new(Direct::new(StandIn::new(file_vm)));
        FileVmSetup::new(file_vm, direct.clone(), Some(direct))
    }

    fn new(
        file_vm: Option<Completion>,
        residency: Arc<dyn Residency>,
        bind: Option<Arc<dyn Bind>>,
    ) -> FileVmSetup {
        let executor = StandInSession::default();
        let guest = Held(executor.seen.clone());
        let ram = usize::try_from(16 * PAGE).unwrap();
        FileVmSetup {
            objects: Objects::new(
                StandIn::new(file_vm),
                residency,
                bind,
                None,
                Box::new(guest),
                SessionPeers {
                    shares: unshared(),
                    listed: crate::listed_alone(),
                },
                Arc::default(),
            ),
            executor,
            memory: GuestMemoryMmap::from_ranges(&[(GuestAddress(RAM), ram)]).unwrap(),
        }
    }

    fn forward<T: IntoBytes + FromBytes + Immutable>(
        &mut self,
        command: u32,
        args: &T,
        segments: &[u8],
        runs: Option<&[PageRun]>,
    ) -> Result<(T, Option<Fence>), Failure> {
        let mut list = Vec::new();
        if let Some(runs) = runs {
            pages::push(&mut list, runs).unwrap();
        }
        let forwarded = self.objects.call(
            &mut self.executor,
            &self.memory,
            ftlproxy_backend_objects::CallArgs {
                nr: ioc_nr(command),
                args: args.as_bytes(),
                segments,
                pages: &mut list,
                max_return_segments: u32::MAX,
            },
            |_| Ok(()),
        )?;
        let ftlproxy_backend_objects::Forwarded::Ready { executed, ended } = forwarded else {
            panic!("file_vm tests expect synchronous Forwarded::Ready");
        };
        assert_eq!(ended, []);
        let returned = executed
            .called
            .result
            .map_err(|errno| Failure::Call(CallError::Refused(errno)))?;
        assert!(returned.is_empty(), "the call returns no segments");
        let args = T::read_from_bytes(&executed.called.args).unwrap();
        Ok((args, executed.fence))
    }

    fn try_create(&mut self, addr: u64, flags: u32) -> Result<u32, Failure> {
        let create = GemCreate {
            size: PAGE,
            flags,
            handle: 0,
            map_offset: 0,
        };
        let runs = [PageRun { addr, len: PAGE }];
        let (created, _) = self.forward(IOCTL_GEM_CREATE, &create, &[], Some(&runs))?;
        Ok(created.handle)
    }

    fn create(&mut self, addr: u64) -> u32 {
        self.try_create(addr, 0).unwrap()
    }

    fn create_host(&mut self) -> u32 {
        let create = GemCreate {
            size: PAGE,
            flags: GEM_CREATE_HOST,
            handle: 0,
            map_offset: 0,
        };
        let (created, _) = self.forward(IOCTL_GEM_CREATE, &create, &[], None).unwrap();
        created.handle
    }

    fn queue(&mut self) -> Result<QueueId, Failure> {
        let (created, _) = self.forward(IOCTL_QUEUE_CREATE, &QueueCreate::default(), &[], None)?;
        Ok(QueueId::new(created.queue).unwrap())
    }

    fn va(&mut self, ops: &[VaOp]) -> Result<(), Failure> {
        let va = Va {
            num_ops: u32::try_from(ops.len()).unwrap(),
            pad: 0,
            ops: 0,
        };
        let mut segments = Vec::new();
        segment::append(&mut segments, ops.as_bytes()).unwrap();
        let (_, fence) = self.forward(IOCTL_VA, &va, &segments, None)?;
        assert_eq!(fence, None, "a bind signals no point");
        Ok(())
    }

    fn submit(&mut self, queue: QueueId) -> Fence {
        let submit = Submit {
            queue: queue.get(),
            num_syncs: 0,
            syncs: 0,
            address: 0x10_0000,
        };
        let (_, fence) = self.forward(IOCTL_SUBMIT, &submit, &[], None).unwrap();
        fence.unwrap()
    }

    fn destroy(&mut self, queue: QueueId) {
        let destroy = QueueDestroy {
            queue: queue.get(),
            pad: 0,
        };
        let (_, fence) = self
            .forward(IOCTL_QUEUE_DESTROY, &destroy, &[], None)
            .unwrap();
        assert_eq!(fence, None);
    }

    fn close(&mut self, object: u32) {
        let close = GemCloseArgs {
            handle: object,
            pad: 0,
        };
        let (closed, _) = self.forward(GEM_CLOSE, &close, &[], None).unwrap();
        assert_eq!(closed.handle, object);
    }

    fn report(&mut self, events: &[SessionEvent]) -> Vec<SessionEvent> {
        let memory = self.memory.clone();
        self.objects
            .reported(&mut self.executor, &memory, events.to_vec())
            .unwrap()
    }

    fn guest(&self, addr: u64, len: usize) -> Vec<u8> {
        let mut bytes = vec![0; len];
        self.memory
            .read_slice(&mut bytes, GuestAddress(addr))
            .unwrap();
        bytes
    }

    fn seen(&self) -> Vec<Seen> {
        self.executor.seen.take()
    }

    fn forget_seen(&self) {
        self.executor.seen.clear();
    }
}

fn sent_ops(args: &[u8], segments: &[u8]) -> Vec<VaOp> {
    let va = Va::read_from_bytes(args).unwrap();
    let mut segments = segments.to_vec();
    let mut list = Segments::new(&mut segments);
    let (ops, rest) = list
        .next()
        .unwrap()
        .unwrap()
        .as_chunks::<{ size_of::<VaOp>() }>();
    assert_eq!((ops.len(), rest.len()), (va.num_ops as usize, 0));
    ops.iter()
        .map(|op| VaOp::read_from_bytes(op).unwrap())
        .collect()
}

fn refused<T: core::fmt::Debug>(result: Result<T, Failure>) -> Errno {
    match result {
        Err(Failure::Refused { errno, .. }) => errno,
        other => panic!("{other:?} is no refusal"),
    }
}

fn denied<T: core::fmt::Debug>(result: Result<T, Failure>) -> Option<Refusal> {
    match result {
        Err(Failure::Denied {
            denied: Denied::Walk(WalkError::Visitor(rule)),
            ..
        }) => rule.downcast().copied(),
        other => panic!("{other:?} is not a walk denied by a rule"),
    }
}

fn split_submit(
    queue: QueueId,
    waits: &[SyncPoint],
    signals: &[SyncPoint],
) -> (SplitSubmit, Vec<u8>) {
    let mut segments = Vec::new();
    for entries in [waits, signals]
        .into_iter()
        .filter(|entries| !entries.is_empty())
    {
        segment::append(&mut segments, entries.as_bytes()).unwrap();
    }
    let split = SplitSubmit {
        queue: queue.get(),
        num_waits: u32::try_from(waits.len()).unwrap(),
        num_signals: u32::try_from(signals.len()).unwrap(),
        address: 0x10_0000,
        ..SplitSubmit::default()
    };
    (split, segments)
}

fn point(point: u64) -> Fence {
    Fence {
        queue: QueueId::new(QUEUE).unwrap(),
        point: NonZeroU64::new(point).unwrap(),
    }
}

fn map(handle: u32, addr: u64) -> VaOp {
    VaOp {
        handle,
        op: VA_OP_MAP,
        offset: 0,
        addr,
        range: PAGE,
    }
}

fn unmap(addr: u64) -> VaOp {
    VaOp {
        op: VA_OP_UNMAP,
        addr,
        range: PAGE,
        ..VaOp::default()
    }
}

#[test]
fn a_queue_uses_the_vm_of_the_file_without_any_ioctl_that_creates_a_vm() {
    let mut setup = FileVmSetup::mirrored(Some(Completion::Syncobj));
    assert_eq!(setup.queue().unwrap(), QueueId::new(QUEUE).unwrap());
    assert_eq!(setup.seen(), [Seen::Call(ioc_nr(IOCTL_QUEUE_CREATE))]);
}

#[test]
fn work_on_the_vm_of_the_file_brings_back_the_pages_that_it_changed_and_the_file_closes_clean() {
    let mut setup = FileVmSetup::mirrored(Some(Completion::Syncobj));
    let object = setup.create(RAM);
    let host = setup.create_host();
    setup
        .va(&[map(object, 0x10_0000), map(host, 0x20_0000)])
        .unwrap();
    let queue = setup.queue().unwrap();
    assert_eq!(setup.submit(queue), point(1));
    setup
        .executor
        .changes
        .extend([(object, (8, vec![9; 8])), (host, (0, vec![9; 8]))]);
    let calls = [
        IOCTL_GEM_CREATE,
        IOCTL_GEM_CREATE,
        IOCTL_VA,
        IOCTL_QUEUE_CREATE,
    ];
    let mut forwarded: Vec<_> = calls.map(|command| Seen::Call(ioc_nr(command))).into();
    forwarded.push(Seen::Call(ioc_nr(IOCTL_SUBMIT)));
    assert_eq!(setup.seen(), forwarded);

    let signalled = [SessionEvent::FenceSignalled(point(1))];
    assert_eq!(setup.report(&signalled), signalled);
    let held = [Seen::ReadChanged(vec![object]), Seen::Hold, Seen::Resume];
    assert_eq!(
        setup.seen(),
        held,
        "only the object in guest RAM comes back"
    );
    assert_eq!(setup.guest(RAM, 16), [[0; 8], [9; 8]].concat());

    setup.va(&[unmap(0x10_0000), unmap(0x20_0000)]).unwrap();
    setup.destroy(queue);
    setup.close(object);
    setup.close(host);
    let closed = [IOCTL_VA, IOCTL_QUEUE_DESTROY, GEM_CLOSE, GEM_CLOSE];
    let closed: Vec<_> = closed.map(|command| Seen::Call(ioc_nr(command))).into();
    assert_eq!(setup.seen(), closed);
}

#[test]
fn a_bind_into_the_vm_of_the_file_maps_guest_ram_in_place_and_keeps_host_objects() {
    let mut setup = FileVmSetup::direct(Some(Completion::Syncobj));
    let object = setup.create(RAM);
    let host = setup.create_host();
    setup
        .va(&[map(object, 0x10_0000), map(host, 0x20_0000)])
        .unwrap();

    let mut seen = setup.seen();
    let Some(Seen::Bind { vm, changes, ops }) = seen.pop() else {
        panic!("the bind went through the in-process session");
    };
    assert_eq!(vm, SessionVm::OfFile);
    let [Change::Map(0x10_0000, start), Change::Unmap(ref over_host)] = changes[..] else {
        panic!("{changes:?} map one run of guest RAM and clear the range of the host object");
    };
    assert_eq!(*over_host, 0x20_0000..0x20_0000 + PAGE);
    let in_place = VaOp {
        handle: 0,
        op: VA_OP_MAP_MEMORY,
        offset: u64::try_from(start).unwrap(),
        addr: 0x10_0000,
        range: PAGE,
    };
    assert_eq!(ops, [in_place, map(host, 0x20_0000)]);
}

#[test]
fn closing_an_object_mapped_in_the_vm_of_the_file_unbinds_it_from_that_vm() {
    let mut setup = FileVmSetup::direct(Some(Completion::Syncobj));
    let object = setup.create(RAM);
    setup.va(&[map(object, 0x10_0000)]).unwrap();
    let queue = setup.queue().unwrap();
    assert_eq!(setup.submit(queue), point(1));
    setup.forget_seen();

    setup.destroy(queue);
    setup.close(object);
    let unbound = Seen::Unbind(SessionVm::OfFile, 0x10_0000..0x10_0000 + PAGE);
    assert_eq!(
        setup.seen(),
        [Seen::Call(ioc_nr(IOCTL_QUEUE_DESTROY)), unbound]
    );
}

#[test]
fn a_driver_whose_files_own_no_vm_refuses_queues_and_binds_that_use_one() {
    let mut setup = FileVmSetup::direct(None);
    let object = setup.create(RAM);
    setup.forget_seen();

    assert_eq!(refused(setup.queue()), Errno::EINVAL);
    assert_eq!(refused(setup.va(&[map(object, 0x10_0000)])), Errno::EINVAL);
    assert_eq!(
        refused(setup.try_create(RAM, GEM_CREATE_VM_PRIVATE)),
        Errno::ENOENT
    );
    assert_eq!(setup.seen(), [], "nothing reached the host");
}

#[test]
fn an_object_private_to_the_vm_of_the_file_binds_into_it() {
    let mut setup = FileVmSetup::direct(Some(Completion::Syncobj));
    let private = setup.try_create(RAM, GEM_CREATE_VM_PRIVATE).unwrap();
    setup.va(&[map(private, 0x10_0000)]).unwrap();
    let seen = setup.seen();
    assert!(matches!(
        seen.as_slice(),
        [Seen::Bind {
            vm: SessionVm::OfFile,
            ..
        }]
    ));
}

#[test]
fn record_list_exec_syncs_mirrored_guest_ram_and_returns_union_scalar() {
    let mut setup = FileVmSetup::mirrored(Some(Completion::Syncobj));
    let object = setup.create(RAM);
    setup.va(&[map(object, 0x10_0000)]).unwrap();
    let queue = setup.queue().unwrap();
    setup.forget_seen();

    setup
        .memory
        .write_slice(&[0x5A; 8], GuestAddress(RAM))
        .unwrap();

    let records = [
        SubmitRecord {
            kind: RECORD_KIND_BATCH,
            count: 1,
            payload: 0,
        },
        SubmitRecord {
            kind: RECORD_KIND_WAIT,
            count: 1,
            payload: 0,
        },
    ];
    let batch = [BatchInfo {
        handle: object,
        pad: 0,
        address: 0x10_0000,
    }];
    let wait = [SyncPoint {
        handle: queue.get(),
        pad: 0,
        point: 1,
    }];
    let mut segments = Vec::new();
    segment::append(&mut segments, records.as_bytes()).unwrap();
    segment::append(&mut segments, batch.as_bytes()).unwrap();
    segment::append(&mut segments, wait.as_bytes()).unwrap();

    let seq = 0x0000_0003_0000_00CC;
    setup.executor.record_submit_seq = seq;
    let input = RecordSubmitIn {
        queue: queue.get(),
        num_records: 2,
        records: 0,
    };
    let arg = RecordSubmit::read_from_bytes(input.as_bytes()).unwrap();
    let (returned, returned_fence) = setup
        .forward(IOCTL_RECORD_SUBMIT, &arg, &segments, None)
        .unwrap();
    assert_eq!(returned_fence, Some(point(1)));
    let out = RecordSubmitOut::read_from_bytes(&returned.as_bytes()[..8]).unwrap();
    assert_eq!(out.seq, seq);
    assert_eq!(
        setup.seen(),
        [
            Seen::Write(vec![object]),
            Seen::Call(ioc_nr(IOCTL_RECORD_SUBMIT))
        ],
        "Mirrored writes dirty guest RAM before record_list exec"
    );

    assert_eq!(
        setup.executor.changes.insert(object, (8, vec![0x7E; 8])),
        None
    );
    let signalled = [SessionEvent::FenceSignalled(point(1))];
    assert_eq!(setup.report(&signalled), signalled);
    assert_eq!(
        setup.seen(),
        [Seen::ReadChanged(vec![object]), Seen::Hold, Seen::Resume],
        "Mirrored reads back changed object pages when record_list exec completes"
    );
    assert_eq!(setup.guest(RAM, 16), [[0x5A; 8], [0x7E; 8]].concat());
}

#[test]
fn the_backend_forwards_a_message_with_the_payload_after_the_struct() {
    let mut setup = FileVmSetup::direct(Some(Completion::Syncobj));
    let head = size_of::<Message>();
    let mut args = [0u8; size_of::<Message>() + 10];
    let reverse = Message {
        kind: MESSAGE_REVERSE,
        pad: 0,
    };
    args[..head].copy_from_slice(reverse.as_bytes());
    args[head..].copy_from_slice(b"0123456789");
    let (returned, fence) = setup.forward(IOCTL_MESSAGE, &args, &[], None).unwrap();
    assert_eq!(fence, None);
    assert_eq!(&returned[..head], reverse.as_bytes());
    assert_eq!(&returned[head..], b"9876543210");
    assert_eq!(setup.seen(), [Seen::Call(ioc_nr(IOCTL_MESSAGE))]);

    let unknown = Message {
        kind: MESSAGE_REVERSE + 1,
        pad: 0,
    };
    args[..head].copy_from_slice(unknown.as_bytes());
    let refused = setup.forward(IOCTL_MESSAGE, &args, &[], None);
    assert_eq!(denied(refused), Some(Refusal::UnknownMessage));
    assert_eq!(setup.seen(), [], "the backend did not call the executor");
}

#[test]
fn the_backend_writes_mirrored_guest_ram_before_a_split_submission_and_reads_changes_after() {
    let mut setup = FileVmSetup::mirrored(Some(Completion::Syncobj));
    let object = setup.create(RAM);
    setup.va(&[map(object, 0x10_0000)]).unwrap();
    let queue = setup.queue().unwrap();
    setup.forget_seen();

    setup
        .memory
        .write_slice(&[0x5A; 8], GuestAddress(RAM))
        .unwrap();
    let (split, segments) = split_submit(queue, &[], &[]);
    let (returned, fence) = setup
        .forward(IOCTL_SPLIT_SUBMIT, &split, &segments, None)
        .unwrap();
    assert_eq!((returned, fence), (split, Some(point(1))));
    assert_eq!(
        setup.seen(),
        [
            Seen::Write(vec![object]),
            Seen::Call(ioc_nr(IOCTL_SPLIT_SUBMIT))
        ]
    );

    assert_eq!(
        setup.executor.changes.insert(object, (8, vec![0x7E; 8])),
        None
    );
    let signalled = [SessionEvent::FenceSignalled(point(1))];
    assert_eq!(setup.report(&signalled), signalled);
    assert_eq!(
        setup.seen(),
        [Seen::ReadChanged(vec![object]), Seen::Hold, Seen::Resume]
    );
    assert_eq!(setup.guest(RAM, 16), [[0x5A; 8], [0x7E; 8]].concat());
}

#[test]
fn the_backend_forwards_a_split_submission_only_with_valid_entries_in_both_arrays() {
    let mut setup = FileVmSetup::direct(Some(Completion::Syncobj));
    let queue = setup.queue().unwrap();
    assert_eq!(setup.submit(queue), point(1));
    setup.forget_seen();

    let wait = SyncPoint {
        handle: queue.get(),
        pad: 0,
        point: 1,
    };
    let (split, segments) = split_submit(queue, &[wait], &[]);
    let (returned, fence) = setup
        .forward(IOCTL_SPLIT_SUBMIT, &split, &segments, None)
        .unwrap();
    assert_eq!((returned, fence), (split, Some(point(2))));
    assert_eq!(setup.seen(), [Seen::Call(ioc_nr(IOCTL_SPLIT_SUBMIT))]);

    let at_point_0 = SyncPoint { point: 0, ..wait };
    let (split, segments) = split_submit(queue, &[at_point_0], &[]);
    let wait_refused = setup.forward(IOCTL_SPLIT_SUBMIT, &split, &segments, None);
    assert_eq!(denied(wait_refused), Some(Refusal::TimelinePoint));
    let (split, segments) = split_submit(queue, &[wait], &[at_point_0]);
    let signal_refused = setup.forward(IOCTL_SPLIT_SUBMIT, &split, &segments, None);
    assert_eq!(denied(signal_refused), Some(Refusal::TimelinePoint));
    assert_eq!(setup.seen(), [], "the backend did not call the executor");
}
