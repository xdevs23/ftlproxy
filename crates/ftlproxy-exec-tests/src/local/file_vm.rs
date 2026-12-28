// SPDX-License-Identifier: GPL-3.0-only

//! The local session of a driver whose files each own one implicit VM, which its queues and its
//! binds use without naming it: the stand-in driver.

use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;

use ftlproxy_core::walk::Completion;
use ftlproxy_exec_local::{LocalSession, SessionTables};
use ftlproxy_executor::{
    BindCall, CallError, Events, GpuAccess, InProcess, MemoryChange, MemoryError, MemoryRun,
    Session,
};
use ftlproxy_file_vm_stand_in::StandIn;
use ftlproxy_file_vm_stand_in::uapi::{
    BatchInfo, GEM_CREATE_HOST, GEM_CREATE_VM_PRIVATE, GemCreate, IOCTL_GEM_CREATE, IOCTL_MESSAGE,
    IOCTL_POINTER_TREE, IOCTL_QUEUE_CREATE, IOCTL_QUEUE_DESTROY, IOCTL_RECORD_SUBMIT,
    IOCTL_SPLIT_SUBMIT, IOCTL_SUBMIT, IOCTL_UNION_OP, IOCTL_VA, MESSAGE_REVERSE, Message,
    PointerGroup, PointerItem, PointerTree, QueueCreate, QueueDestroy, RECORD_KIND_BATCH,
    RECORD_KIND_WAIT, RecordSubmit, RecordSubmitIn, RecordSubmitOut, SplitSubmit, Submit,
    SubmitRecord, SyncPoint, UnionOp, UnionOpIn, UnionOpOut, VA_OP_MAP, VA_OP_MAP_MEMORY,
    VA_OP_UNMAP, Va, VaOp,
};
use ftlproxy_host_driver::page_size;
use ftlproxy_mutex_lock::lock;
use ftlproxy_uapi::drm::{_IOC_SIZEMASK, _IOC_SIZESHIFT};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::session::{Fence, ObjectId, SessionEvent, SessionVm};
use ftlproxy_wire::{Errno, SessionId};
use vm_memory::MmapRegion;
use zerocopy::{FromBytes, Immutable, IntoBytes};

use self::node::{SeenGroup, SeenPointerTree, SeenUnionOp, StandInNode, node_file};
use super::bytes::read;
use super::{fence, list};

mod bind_queue;
mod node;
mod queue_with_object;

const GUEST_MEMORY_AT: u64 = 0x10_0000;
const HOST_OBJECT_AT: u64 = 0x20_0000;

type StandInSession = LocalSession<StandIn>;

struct StandInSetup {
    node: Arc<StandInNode>,
    session: StandInSession,
}

/// Events that a session sent to a test that expects none. They fail the test when the session
/// goes, in the thread of the test, which drops the last copy of the events callback after the
/// threads of the session ended.
#[derive(Default)]
struct UnexpectedEvents(Mutex<Vec<SessionEvent>>);

impl Drop for UnexpectedEvents {
    fn drop(&mut self) {
        let sent = lock(&self.0);
        if !thread::panicking() {
            assert!(
                sent.is_empty(),
                "the session sent {sent:?}, which the test does not expect"
            );
        }
    }
}

/// A session for a test that does not complete work, so the session does not send events.
fn session(file_vm: Option<Completion>) -> StandInSetup {
    let unexpected = UnexpectedEvents::default();
    session_with_events(
        file_vm,
        Arc::new(move |event| lock(&unexpected.0).push(event)),
    )
}

fn watched_session(file_vm: Option<Completion>) -> (StandInSetup, Receiver<SessionEvent>) {
    let (sender, events) = mpsc::channel();
    let setup = session_with_events(file_vm, Arc::new(move |event| sender.send(event).unwrap()));
    (setup, events)
}

fn session_with_events(file_vm: Option<Completion>, events: Events) -> StandInSetup {
    let node = Arc::new(StandInNode::new());
    let session = LocalSession::new(
        SessionId(1),
        StandIn::new(file_vm),
        node_file(&node),
        events,
        None,
        page_size(),
        SessionTables::default(),
    )
    .unwrap();
    StandInSetup { node, session }
}

fn call<T: FromBytes + IntoBytes + Immutable>(
    session: &mut StandInSession,
    command: u32,
    args: &T,
    segments: &[u8],
) -> Result<(T, Option<Fence>), Errno> {
    let executed = session
        .call(ioc_nr(command), args.as_bytes(), segments)
        .map_err(|error| error.errno())?;
    assert_eq!(executed.called.result?, Vec::<u8>::new());
    Ok((
        T::read_from_bytes(&executed.called.args).unwrap(),
        executed.fence,
    ))
}

fn page() -> u64 {
    page_size().get()
}

fn create_object(session: &mut StandInSession, flags: u32) -> Result<u32, Errno> {
    let create = GemCreate {
        size: page(),
        flags,
        handle: 0,
        map_offset: 0,
    };
    Ok(call(session, IOCTL_GEM_CREATE, &create, &[])?.0.handle)
}

fn create_host_object(session: &mut StandInSession) -> u32 {
    create_object(session, GEM_CREATE_HOST).unwrap()
}

fn create_queue(session: &mut StandInSession) -> Result<u32, Errno> {
    let (created, _) = call(session, IOCTL_QUEUE_CREATE, &QueueCreate::default(), &[])?;
    Ok(created.queue)
}

fn va(ops: &[VaOp]) -> (Va, Vec<u8>) {
    let va = Va {
        num_ops: u32::try_from(ops.len()).unwrap(),
        pad: 0,
        ops: 0,
    };
    (va, list(&[ops.as_bytes()]))
}

fn map_object(session: &mut StandInSession, object: u32) -> Result<(), Errno> {
    let op = VaOp {
        handle: object,
        op: VA_OP_MAP,
        offset: 0,
        addr: HOST_OBJECT_AT,
        range: page(),
    };
    let (va, segments) = va(&[op]);
    call(session, IOCTL_VA, &va, &segments).map(|(_, fence)| assert_eq!(fence, None))
}

fn guest_memory() -> Arc<MmapRegion> {
    let len = usize::try_from(page()).unwrap();
    let prot = libc::PROT_READ | libc::PROT_WRITE;
    let flags = libc::MAP_ANONYMOUS | libc::MAP_PRIVATE;
    Arc::new(MmapRegion::build(None, len, prot, flags).unwrap())
}

fn in_place(memory: &MmapRegion) -> VaOp {
    VaOp {
        handle: 0,
        op: VA_OP_MAP_MEMORY,
        offset: memory.as_ptr().addr() as u64,
        addr: GUEST_MEMORY_AT,
        range: page(),
    }
}

/// Maps the guest memory in place, as the backend rewrites a bind of an object in guest RAM.
fn map_guest_memory(session: &mut StandInSession, memory: &Arc<MmapRegion>) -> Result<(), Errno> {
    let run = MemoryRun {
        memory: memory.clone(),
        offset: 0,
        len: usize::try_from(page()).unwrap(),
        addr: GUEST_MEMORY_AT,
    };
    let (va, segments) = va(&[in_place(memory)]);
    let bind = BindCall {
        nr: ioc_nr(IOCTL_VA),
        vm: SessionVm::OfFile,
        changes: vec![MemoryChange::Map {
            run,
            access: GpuAccess::ReadWrite,
        }],
        args: va.as_bytes(),
        segments: &segments,
        max_return_segments: u32::MAX,
    };
    let executed = session.bind_call(bind).map_err(|error| error.errno())?;
    assert_eq!(executed.called.result?, Vec::<u8>::new());
    Ok(())
}

fn submit(session: &mut StandInSession, queue: u32) -> Option<Fence> {
    let submit = Submit {
        queue,
        num_syncs: 0,
        syncs: 0,
        address: GUEST_MEMORY_AT,
    };
    call(session, IOCTL_SUBMIT, &submit, &[]).unwrap().1
}

#[test]
fn a_queue_uses_the_vm_of_the_file_without_any_ioctl_that_creates_a_vm() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    assert_eq!(create_queue(&mut session), Ok(1), "the id of the executor");
    assert_eq!(node.commands(), [IOCTL_QUEUE_CREATE]);
    assert_eq!(node.fake().state().queues.len(), 1);
}

#[test]
fn a_host_object_and_guest_memory_map_into_the_vm_of_the_file() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let object = create_host_object(&mut session);
    map_object(&mut session, object).unwrap();
    let memory = guest_memory();
    map_guest_memory(&mut session, &memory).unwrap();

    let [host_op, memory_op] = node.ops()[..] else {
        panic!("{:?} are not the two maps", node.ops());
    };
    assert_eq!((host_op.op, host_op.addr), (VA_OP_MAP, HOST_OBJECT_AT));
    assert!(node.fake().state().objects.contains_key(&host_op.handle));
    assert_eq!(memory_op, in_place(&memory));
    assert_eq!(
        Arc::strong_count(&memory),
        2,
        "the session keeps the mapped memory"
    );
}

#[test]
fn work_in_the_vm_of_the_file_signals_its_timeline_and_its_bytes_come_back_before_a_clean_close() {
    let (StandInSetup { node, mut session }, events) = watched_session(Some(Completion::Syncobj));
    let queue = create_queue(&mut session).unwrap();
    let object = create_host_object(&mut session);
    map_object(&mut session, object).unwrap();
    let memory = guest_memory();
    map_guest_memory(&mut session, &memory).unwrap();

    assert_eq!(submit(&mut session, queue), Some(fence(queue, 1)));
    let timeline = node.fake().state().submitted[0].0;
    assert_eq!(node.fake().state().submitted, [(timeline, 1)]);
    let handle = node.ops()[0].handle;
    node.fake().store(handle, 8, 0x0102_0304);
    node.fake().complete();
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::FenceSignalled(fence(queue, 1)))
    );
    let written = 0x0102_0304u64.to_ne_bytes();
    assert_eq!(read(&mut session, object, 8, 8), Ok(written.to_vec()));

    session
        .unbind(SessionVm::OfFile, GUEST_MEMORY_AT, page())
        .unwrap();
    let unmapped = VaOp {
        op: VA_OP_UNMAP,
        addr: GUEST_MEMORY_AT,
        range: page(),
        ..VaOp::default()
    };
    assert_eq!(node.ops().last(), Some(&unmapped));
    assert_eq!(Arc::strong_count(&memory), 1, "nothing maps the memory");
    let destroy = QueueDestroy { queue, pad: 0 };
    let destroyed = call(&mut session, IOCTL_QUEUE_DESTROY, &destroy, &[]);
    assert_eq!(destroyed, Ok((destroy, None)));
    assert_eq!(node.fake().state().queues, Vec::<u32>::new());
    drop(session);
    assert!(
        node.fake().state().syncobjs.is_empty(),
        "the timeline is gone"
    );
}

#[test]
fn a_driver_whose_files_own_no_vm_refuses_queues_and_binds_that_use_one() {
    let StandInSetup { node, mut session } = session(None);
    let object = create_host_object(&mut session);

    assert_eq!(create_queue(&mut session), Err(Errno::EINVAL));
    assert_eq!(map_object(&mut session, object), Err(Errno::EINVAL));
    assert_eq!(
        create_object(&mut session, GEM_CREATE_HOST | GEM_CREATE_VM_PRIVATE),
        Err(Errno::ENOENT)
    );
    let memory = guest_memory();
    assert_eq!(map_guest_memory(&mut session, &memory), Err(Errno::EINVAL));
    assert_eq!(
        session.unbind(SessionVm::OfFile, GUEST_MEMORY_AT, page()),
        Err(MemoryError::UnknownVm(SessionVm::OfFile))
    );
    assert_eq!(
        node.commands(),
        [IOCTL_GEM_CREATE],
        "nothing else reached the node"
    );
    assert_eq!(Arc::strong_count(&memory), 1);
}

#[test]
fn an_object_private_to_the_vm_of_the_file_binds_in_it_and_refuses_export() {
    let mut session = session(Some(Completion::Syncobj)).session;
    let private = create_object(&mut session, GEM_CREATE_HOST | GEM_CREATE_VM_PRIVATE).unwrap();
    map_object(&mut session, private).unwrap();
    assert!(matches!(
        session.export(ObjectId::new(private).unwrap()),
        Err(CallError::Refused(Errno::EPERM))
    ));
}

#[test]
fn union_ioctl_preserves_output_arm_and_scrubs_non_overlapping_input_on_host() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let obj_a = create_host_object(&mut session);
    let obj_b = create_host_object(&mut session);
    let host_handles: Vec<u32> = {
        let mut keys: Vec<u32> = node.fake().state().objects.keys().copied().collect();
        keys.sort_unstable();
        keys
    };

    let input = UnionOpIn {
        handle: obj_a,
        must_be_zero: 0,
        data_ptr: 0,
        data_len: 4,
        tail_handle: obj_b,
        tail_ptr: 0,
        tail_len: 5,
        pad: 0,
    };
    let expected_out = UnionOpOut {
        result_id: 55,
        status: 0xABCD_1234,
        sequence: 0x0102_0304_0506_0708,
    };
    node.set_union_out(expected_out);
    let segments = list(&[b"abcd", b"efghi"]);
    let arg = UnionOp::read_from_bytes(input.as_bytes()).unwrap();
    let (returned, _) = call(&mut session, IOCTL_UNION_OP, &arg, &segments).unwrap();

    assert_eq!(
        node.union_ops(),
        [SeenUnionOp {
            handle: host_handles[0],
            tail_handle: host_handles[1],
            data: b"abcd".to_vec(),
            tail: b"efghi".to_vec(),
        }]
    );
    let out = UnionOpOut::read_from_bytes(&returned.as_bytes()[..size_of::<UnionOpOut>()]).unwrap();
    assert_eq!(out, expected_out);
    let after = UnionOpIn::read_from_bytes(returned.as_bytes()).unwrap();
    assert_eq!(after.tail_handle, obj_b, "host handle scrubbed back to id");
    assert_eq!(after.tail_ptr, 0, "host pointer scrubbed back to 0");

    node.set_fail_next(Errno::EINVAL);
    let executed = session
        .call(ioc_nr(IOCTL_UNION_OP), arg.as_bytes(), &segments)
        .unwrap();
    assert_eq!(executed.called.result, Err(Errno::EINVAL));
    assert_eq!(
        UnionOpIn::read_from_bytes(&executed.called.args).unwrap(),
        input,
        "failed union call scrubs all host pointers and handles back to request"
    );
}

#[test]
fn pointer_tree_rebuilds_three_levels_of_host_pointers_and_scrubs_them() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let obj_a = create_host_object(&mut session);
    let obj_b = create_host_object(&mut session);
    let host_handles: Vec<u32> = {
        let mut keys: Vec<u32> = node.fake().state().objects.keys().copied().collect();
        keys.sort_unstable();
        keys
    };

    let groups = [
        PointerGroup {
            handle: obj_a,
            num_items: 2,
            items: 0,
        },
        PointerGroup {
            handle: obj_b,
            num_items: 1,
            items: 0,
        },
    ];
    let items0 = [
        PointerItem {
            tag: 10,
            data_len: 3,
            data: 0,
        },
        PointerItem {
            tag: 20,
            data_len: 2,
            data: 0,
        },
    ];
    let items1 = [PointerItem {
        tag: 30,
        data_len: 4,
        data: 0,
    }];
    let segments = list(&[
        groups.as_bytes(),
        items0.as_bytes(),
        b"foo",
        b"ba",
        items1.as_bytes(),
        b"quux",
        b"end!",
    ]);
    let tree = PointerTree {
        num_groups: 2,
        tail_len: 4,
        groups: 0,
        tail_blob: 0,
    };
    let (returned, _) = call(&mut session, IOCTL_POINTER_TREE, &tree, &segments).unwrap();
    assert_eq!(returned, tree, "host pointers scrubbed back to 0");
    assert_eq!(
        node.pointer_trees(),
        [SeenPointerTree {
            groups: vec![
                SeenGroup {
                    handle: host_handles[0],
                    items: vec![(10, b"foo".to_vec()), (20, b"ba".to_vec())],
                },
                SeenGroup {
                    handle: host_handles[1],
                    items: vec![(30, b"quux".to_vec())],
                },
            ],
            tail: b"end!".to_vec(),
        }]
    );
}

#[test]
fn record_list_exec_translates_waits_injects_timeline_signal_and_returns_union_scalar() {
    let (StandInSetup { node, mut session }, events) = watched_session(Some(Completion::Syncobj));
    let queue_a = create_queue(&mut session).unwrap();
    let queue_b = create_queue(&mut session).unwrap();
    let obj = create_host_object(&mut session);
    let host_obj = *node.fake().state().objects.keys().next().unwrap();

    assert_eq!(submit(&mut session, queue_a), Some(fence(queue_a, 1)));
    let timeline_a = node.fake().state().submitted[0].0;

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
        handle: obj,
        pad: 0,
        address: 0x30_0000,
    }];
    let wait = [SyncPoint {
        handle: queue_a,
        pad: 0,
        point: 1,
    }];
    let segments = list(&[records.as_bytes(), batch.as_bytes(), wait.as_bytes()]);

    let seq = 0x0000_0004_0000_0077;
    node.set_record_submit_seq(seq);
    let input = RecordSubmitIn {
        queue: queue_b,
        num_records: 2,
        records: 0,
    };
    let arg = RecordSubmit::read_from_bytes(input.as_bytes()).unwrap();
    let (returned, returned_fence) =
        call(&mut session, IOCTL_RECORD_SUBMIT, &arg, &segments).unwrap();

    assert_eq!(returned_fence, Some(fence(queue_b, 1)));
    let out = RecordSubmitOut::read_from_bytes(&returned.as_bytes()[..8]).unwrap();
    assert_eq!(out.seq, seq, "union output scalar preserved by Collect");
    let after = RecordSubmitIn::read_from_bytes(returned.as_bytes()).unwrap();
    assert_eq!(after.records, 0, "host pointer table scrubbed");

    let [seen]: [_; 1] = node.record_submits().try_into().unwrap();
    assert_eq!(
        seen.batches,
        [BatchInfo {
            handle: host_obj,
            pad: 0,
            address: 0x30_0000,
        }]
    );
    assert_eq!(
        seen.waited,
        [(timeline_a, 1)],
        "queue wait translated to host timeline syncobj"
    );
    assert_eq!(seen.signalled.len(), 1, "host injected signal record");
    assert_eq!(seen.signalled[0].1, 1);

    node.fake().complete();
    let mut got = vec![events.recv().unwrap(), events.recv().unwrap()];
    got.sort_by_key(|event| match event {
        SessionEvent::FenceSignalled(f) => (f.queue.get(), f.point.get()),
        SessionEvent::Lost(_)
        | SessionEvent::WatchFired { .. }
        | SessionEvent::TimelineSignalled { .. }
        | SessionEvent::QueueBanned(_) => (0, 0),
    });
    assert_eq!(
        got,
        [
            SessionEvent::FenceSignalled(fence(queue_a, 1)),
            SessionEvent::FenceSignalled(fence(queue_b, 1)),
        ]
    );

    node.set_fail_next(Errno::EINVAL);
    let executed = session
        .call(ioc_nr(IOCTL_RECORD_SUBMIT), arg.as_bytes(), &segments)
        .unwrap();
    assert_eq!(executed.called.result, Err(Errno::EINVAL));
    assert_eq!(
        RecordSubmitIn::read_from_bytes(&executed.called.args).unwrap(),
        input,
        "failed record_list exec scrubs all fields back to request"
    );
}

#[test]
fn the_host_appends_the_completion_signal_only_to_the_signal_array_of_a_split_submission() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let first = create_queue(&mut session).unwrap();
    let second = create_queue(&mut session).unwrap();
    assert_eq!(submit(&mut session, first), Some(fence(first, 1)));
    let first_timeline = node.fake().state().submitted[0].0;

    let waits = [SyncPoint {
        handle: first,
        pad: 0,
        point: 1,
    }];
    let split = SplitSubmit {
        queue: second,
        num_waits: 1,
        address: GUEST_MEMORY_AT,
        ..SplitSubmit::default()
    };
    let segments = list(&[waits.as_bytes()]);
    let (returned, returned_fence) =
        call(&mut session, IOCTL_SPLIT_SUBMIT, &split, &segments).unwrap();

    assert_eq!(returned_fence, Some(fence(second, 1)));
    assert_eq!(
        returned, split,
        "the guest gets back the counts and addresses that it sent"
    );
    let state = node.fake().state();
    assert_eq!(
        state.waited,
        [(first_timeline, 1)],
        "the host does not append a signal to the wait array"
    );
    let [first_signal, (second_timeline, 1)] = state.submitted[..] else {
        panic!(
            "{:?} are not the signals of the two submissions",
            state.submitted
        );
    };
    assert_eq!(first_signal, (first_timeline, 1));
    assert_ne!(
        second_timeline, first_timeline,
        "each queue has its timeline"
    );
}

#[test]
fn a_caller_sized_call_runs_on_the_node_with_a_command_that_encodes_the_call_length() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let message = Message {
        kind: MESSAGE_REVERSE,
        pad: 0,
    };
    let args = [message.as_bytes(), b"payload"].concat();

    let executed = session.call(ioc_nr(IOCTL_MESSAGE), &args, &[]).unwrap();

    assert_eq!(executed.called.result, Ok(Vec::new()));
    assert_eq!(
        executed.called.args,
        [message.as_bytes(), b"daolyap"].concat(),
        "the returned bytes contain the message, then the payload that the node reversed"
    );
    let size_field = _IOC_SIZEMASK << _IOC_SIZESHIFT;
    let call_length = u32::try_from(args.len()).unwrap() << _IOC_SIZESHIFT;
    assert_eq!(
        node.commands(),
        [(IOCTL_MESSAGE & !size_field) | call_length]
    );
}

#[test]
fn a_caller_sized_call_shorter_than_the_struct_fails_with_einval() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let message = Message {
        kind: MESSAGE_REVERSE,
        pad: 0,
    };

    let refused = session.call(
        ioc_nr(IOCTL_MESSAGE),
        &message.as_bytes()[..size_of::<Message>() - 1],
        &[],
    );

    assert_eq!(
        refused.map_err(|error| error.errno()).err(),
        Some(Errno::EINVAL)
    );
    assert_eq!(
        node.commands(),
        Vec::<u32>::new(),
        "the executor does not send a call shorter than the struct to the node"
    );
}

#[test]
fn a_message_of_an_unknown_kind_fails_with_einval_and_does_not_run_on_the_node() {
    let StandInSetup { node, mut session } = session(Some(Completion::Syncobj));
    let message = Message {
        kind: MESSAGE_REVERSE + 1,
        pad: 0,
    };
    let args = [message.as_bytes(), b"payload"].concat();

    let refused = session.call(ioc_nr(IOCTL_MESSAGE), &args, &[]);

    assert_eq!(
        refused.map_err(|error| error.errno()).err(),
        Some(Errno::EINVAL)
    );
    assert_eq!(node.commands(), Vec::<u32>::new());
}
