// SPDX-License-Identifier: GPL-3.0-only

//! The guest half of a driver whose files each own one implicit VM, which its queues and its binds
//! use without naming it: the stand-in driver.

use core::num::NonZeroU64;

use ftlproxy_core::walk::{Completion, DriverQueueState, Queue};
use ftlproxy_file_vm_stand_in::StandIn;
use ftlproxy_file_vm_stand_in::uapi::{
    BatchInfo, GEM_CREATE_HOST, GEM_CREATE_VM_PRIVATE, GemCreate, IOCTL_GEM_CREATE,
    IOCTL_POINTER_TREE, IOCTL_QUEUE_CREATE, IOCTL_QUEUE_DESTROY, IOCTL_RECORD_SUBMIT, IOCTL_SUBMIT,
    IOCTL_UNION_OP, IOCTL_VA, PointerGroup, PointerItem, PointerTree, QueueCreate, QueueDestroy,
    RECORD_KIND_BATCH, RECORD_KIND_SIGNAL, RECORD_KIND_WAIT, RecordSubmit, RecordSubmitIn,
    RecordSubmitOut, SYNC_SIGNAL, Submit, SubmitRecord, SyncEntry, SyncPoint, UnionOp, UnionOpIn,
    UnionOpOut, VA_OP_MAP, VA_OP_UNMAP, Va, VaOp,
};
use ftlproxy_guest::share::{Exporting, Liveness};
use ftlproxy_guest::wait::{Slept, Target, WatchState};
use ftlproxy_guest::{Backend, Submitted, UserMemory, Wait, Waits, enter_file_vm, forward};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{Executed, Fence, ObjectId, SessionVm, WatchId};
use ftlproxy_wire::{Called, Errno, Reply, Request, RequestId, SessionId, SessionObject};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::file::GuestFile;
use super::{CREATOR, FIRST_ID, POINT, QUEUE, id, queue_id};
use crate::tests::{BASE, GUEST_PAGE_SIZE, Guest, Memory};

/// A call of the guest that reached the host: its command and its argument struct.
struct Sent {
    nr: u32,
    args: Vec<u8>,
    segments: Vec<Vec<u8>>,
}

/// The host of the stand-in driver, which creates objects and one queue and runs every bind and
/// submit that reaches it.
#[derive(Default)]
struct StandInHost {
    sent: Vec<Sent>,
    objects: u32,
    request: Vec<u8>,
    reply: Vec<u8>,
    fail_next: Option<Errno>,
    union_out: Option<UnionOpOut>,
    record_submit_seq: u64,
}

impl Backend for StandInHost {
    fn session(&mut self) -> Result<SessionId, Errno> {
        Ok(CREATOR)
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        _: usize,
        _: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        self.request.clear();
        request.encode(RequestId(1), &mut self.request).unwrap();
        let (id, Request::Call(call)) = Request::decode(&mut self.request).unwrap() else {
            panic!("only calls reach this host");
        };
        let mut args = call.args.to_vec();
        let nr = call.nr;
        self.sent.push(Sent {
            nr,
            args: call.args.to_vec(),
            segments: Segments::new(call.segments)
                .map(|segment| segment.unwrap().to_vec())
                .collect(),
        });
        let result = if let Some(errno) = self.fail_next.take() {
            Err(errno)
        } else {
            if nr == ioc_nr(IOCTL_GEM_CREATE) {
                GemCreate::mut_from_bytes(&mut args).unwrap().handle = FIRST_ID + self.objects;
                self.objects += 1;
            } else if nr == ioc_nr(IOCTL_QUEUE_CREATE) {
                QueueCreate::mut_from_bytes(&mut args).unwrap().queue = QUEUE;
            } else if nr == ioc_nr(IOCTL_UNION_OP)
                && let Some(out) = self.union_out
            {
                args[..size_of::<UnionOpOut>()].copy_from_slice(out.as_bytes());
            } else if nr == ioc_nr(IOCTL_RECORD_SUBMIT) {
                let out = RecordSubmitOut {
                    seq: self.record_submit_seq,
                };
                args[..size_of::<RecordSubmitOut>()].copy_from_slice(out.as_bytes());
            }
            Ok(&[][..])
        };
        let fence = (result.is_ok()
            && (nr == ioc_nr(IOCTL_SUBMIT) || nr == ioc_nr(IOCTL_RECORD_SUBMIT)))
        .then(|| Fence {
            queue: queue_id(QUEUE),
            point: NonZeroU64::new(POINT).unwrap(),
        });
        let executed = Executed {
            called: Called {
                result,
                args: &args[..],
            },
            fence,
            banned_queue: None,
            bind_queue: None,
        };
        self.reply.clear();
        Reply::Called(executed).encode(id, &mut self.reply).unwrap();
        Ok(Reply::decode(&mut self.reply).unwrap().1)
    }

    fn wake(&mut self) {}
}

impl Waits for StandInHost {
    fn opened(&mut self) -> Result<Option<SessionId>, Errno> {
        Ok(Some(CREATOR))
    }

    fn woken(&mut self) -> u64 {
        0
    }

    fn sleep(&mut self, _: u64, _: u64) -> Slept {
        unreachable!("the stand-in driver has no wait ioctl")
    }

    fn ticks(&mut self, timeout: i64, _: bool) -> u64 {
        timeout.unsigned_abs()
    }

    fn mapped(&mut self, _: u64) -> Option<(SessionObject, u64)> {
        None
    }

    fn watch(&mut self, _: Target) -> Result<WatchId, Errno> {
        unreachable!("the stand-in driver has no wait ioctl")
    }

    fn state(&mut self, _: SessionId, _: WatchId) -> Option<WatchState> {
        unreachable!("the stand-in driver has no wait ioctl")
    }

    fn cancel(&mut self, _: SessionId, _: WatchId) {
        unreachable!("the stand-in driver has no wait ioctl")
    }
}

/// A guest file of the stand-in driver, opened as the forwarder opens one.
struct FileVmSetup {
    driver: StandIn,
    host: StandInHost,
    file: GuestFile,
    memory: Memory,
}

impl FileVmSetup {
    fn new(file_vm: Option<Completion>) -> FileVmSetup {
        let driver = StandIn::new(file_vm);
        let mut file = GuestFile::default();
        enter_file_vm(&driver, &mut file.vms).unwrap();
        FileVmSetup {
            driver,
            host: StandInHost::default(),
            file,
            memory: Memory(vec![0; 0x1000]),
        }
    }

    fn forward<T: IntoBytes + FromBytes>(
        &mut self,
        command: u32,
        args: &mut T,
    ) -> Result<(), Errno> {
        let mut guest = Guest {
            now: 0,
            page_size: GUEST_PAGE_SIZE,
        };
        let result = forward::<_, _, _, _, Vec<u8>>(
            &self.driver,
            &mut self.host,
            &mut self.file,
            &mut self.memory,
            &mut guest,
            ioc_nr(command),
            args.as_mut_bytes(),
        );
        self.file.held.clear();
        self.file.mapped.clear();
        result
    }

    fn write_at_base(&mut self, value: &(impl IntoBytes + Immutable + ?Sized)) {
        self.memory.write(BASE, value.as_bytes()).unwrap();
    }

    fn write_at(&mut self, offset: u64, value: &(impl IntoBytes + Immutable + ?Sized)) -> u64 {
        let addr = BASE + offset;
        self.memory.write(addr, value.as_bytes()).unwrap();
        addr
    }

    fn try_create(&mut self, flags: u32) -> Result<u32, Errno> {
        let mut create = GemCreate {
            size: GUEST_PAGE_SIZE.get(),
            flags,
            handle: 0,
        };
        self.forward(IOCTL_GEM_CREATE, &mut create)?;
        Ok(create.handle)
    }

    fn create(&mut self, flags: u32) -> u32 {
        self.try_create(flags).unwrap()
    }

    fn queue(&mut self) -> Result<u32, Errno> {
        let mut create = QueueCreate::default();
        self.forward(IOCTL_QUEUE_CREATE, &mut create)?;
        Ok(create.queue)
    }

    fn va(&mut self, ops: &[VaOp]) -> Result<(), Errno> {
        self.write_at_base(ops);
        let mut va = Va {
            num_ops: u32::try_from(ops.len()).unwrap(),
            pad: 0,
            ops: BASE,
        };
        self.forward(IOCTL_VA, &mut va)
    }

    fn bound(&self) -> Vec<Option<ObjectId>> {
        let mappings = self.file.vms[&SessionVm::OfFile].bindings.mappings();
        mappings
            .iter()
            .map(|m| m.object.as_ref().map(|object| object.id(CREATOR).unwrap()))
            .collect()
    }

    fn sent_commands(&self) -> Vec<u32> {
        self.host.sent.iter().map(|sent| sent.nr).collect()
    }
}

fn map(handle: u32, addr: u64) -> VaOp {
    VaOp {
        handle,
        op: VA_OP_MAP,
        offset: 0,
        addr,
        range: GUEST_PAGE_SIZE.get(),
    }
}

fn unmap(addr: u64) -> VaOp {
    VaOp {
        op: VA_OP_UNMAP,
        addr,
        range: GUEST_PAGE_SIZE.get(),
        ..VaOp::default()
    }
}

#[test]
fn a_file_of_a_driver_whose_files_own_a_vm_holds_that_vm_from_its_open_on() {
    let setup = FileVmSetup::new(Some(Completion::Syncobj));
    let vms: Vec<_> = setup.file.vms.keys().copied().collect();
    assert_eq!(vms, [SessionVm::OfFile]);
    assert_eq!(
        setup.file.vms[&SessionVm::OfFile].completion,
        Completion::Syncobj
    );
}

#[test]
fn a_queue_uses_the_vm_of_the_file_without_any_ioctl_that_creates_a_vm() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let queue = setup.queue().unwrap();
    assert_eq!(queue, QUEUE);
    assert_eq!(setup.sent_commands(), [ioc_nr(IOCTL_QUEUE_CREATE)]);
    let created = Queue {
        state: DriverQueueState::new(0),
        completion: Completion::Syncobj,
    };
    assert_eq!(setup.file.queues[&queue_id(QUEUE)], created);
}

#[test]
fn binds_of_an_object_in_guest_ram_and_of_one_on_the_host_land_in_the_vm_of_the_file() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let guest_ram = setup.create(0);
    let host = setup.create(GEM_CREATE_HOST);
    setup
        .va(&[map(guest_ram, 0x10_0000), map(host, 0x20_0000)])
        .unwrap();

    let sent = setup.host.sent.last().unwrap();
    assert_eq!(sent.nr, ioc_nr(IOCTL_VA));
    let va = Va::read_from_bytes(&sent.args).unwrap();
    assert_eq!((va.num_ops, va.ops), (2, 0), "the ops travel in a segment");
    let ops = <[VaOp; 2]>::read_from_bytes(&sent.segments[0]).unwrap();
    let host_ids = [ops[0].handle, ops[1].handle];
    assert_eq!(host_ids, [FIRST_ID, FIRST_ID + 1]);
    assert_eq!(setup.bound(), [Some(id(FIRST_ID)), Some(id(FIRST_ID + 1))]);
}

#[test]
fn work_on_a_queue_of_the_vm_of_the_file_signals_its_syncobj_and_the_file_closes_clean() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let queue = setup.queue().unwrap();
    let object = setup.create(0);
    setup.va(&[map(object, 0x10_0000)]).unwrap();

    let signal = SyncEntry {
        handle: 5,
        flags: SYNC_SIGNAL,
        point: 1,
        addr: 0,
    };
    setup.write_at_base(&[signal]);
    let mut submit = Submit {
        queue,
        num_syncs: 1,
        syncs: BASE,
        address: 0x10_0000,
    };
    setup.forward(IOCTL_SUBMIT, &mut submit).unwrap();
    assert_eq!(setup.file.signalled, [(5, Some(1))]);
    let running = Submitted::Running {
        session: CREATOR,
        fence: Fence {
            queue: queue_id(QUEUE),
            point: NonZeroU64::new(POINT).unwrap(),
        },
    };
    assert_eq!(setup.file.signalled_with, Some(running));

    setup.va(&[unmap(0x10_0000)]).unwrap();
    assert_eq!(setup.bound(), []);
    let mut destroy = QueueDestroy { queue, pad: 0 };
    setup.forward(IOCTL_QUEUE_DESTROY, &mut destroy).unwrap();
    assert!(setup.file.queues.is_empty());
    assert_eq!(setup.file.idled, [queue_id(QUEUE)], "the work went first");
    assert_eq!(setup.file.removed, [queue_id(QUEUE)]);
}

#[test]
fn a_driver_whose_files_own_no_vm_refuses_queues_and_binds_that_use_one() {
    let mut setup = FileVmSetup::new(None);
    assert!(setup.file.vms.is_empty());
    let object = setup.create(0);

    assert_eq!(setup.queue(), Err(Errno::EINVAL));
    assert_eq!(setup.va(&[map(object, 0x10_0000)]), Err(Errno::EINVAL));
    assert_eq!(setup.try_create(GEM_CREATE_VM_PRIVATE), Err(Errno::ENOENT));
    assert_eq!(setup.sent_commands(), [ioc_nr(IOCTL_GEM_CREATE)]);
    assert!(setup.file.queues.is_empty());
}

struct AllLive;

impl Liveness for AllLive {
    fn live(&self, _: SessionId) -> bool {
        true
    }
}

#[test]
fn an_object_private_to_the_vm_of_the_file_binds_in_it_and_refuses_export() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let private = setup.create(GEM_CREATE_VM_PRIVATE);
    let shared = setup.create(0);
    setup.va(&[map(private, 0x10_0000)]).unwrap();
    assert_eq!(setup.bound(), [Some(id(FIRST_ID))]);
    assert_eq!(
        setup.file.handles[&private]
            .0
            .homes()
            .export(Some(CREATOR), &AllLive),
        Err(Errno::EPERM)
    );
    assert_eq!(
        setup.file.handles[&shared]
            .0
            .homes()
            .export(Some(CREATOR), &AllLive),
        Ok(Exporting::From(SessionObject {
            session: CREATOR,
            object: id(FIRST_ID + 1),
        }))
    );
}

#[test]
fn union_ioctl_preserves_output_arm_on_success_and_restores_all_input_on_failure() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let obj_a = setup.create(0);
    let obj_b = setup.create(0);
    let data_ptr = setup.write_at(0x100, b"hello");
    let tail_ptr = setup.write_at(0x200, b"world!");

    let input = UnionOpIn {
        handle: obj_a,
        must_be_zero: 0,
        data_ptr,
        data_len: 5,
        tail_handle: obj_b,
        tail_ptr,
        tail_len: 6,
        pad: 0,
    };
    let expected_out = UnionOpOut {
        result_id: 77,
        status: 0xDEAD_BEEF,
        sequence: 0x1122_3344_5566_7788,
    };
    setup.host.union_out = Some(expected_out);

    let mut arg = UnionOp::read_from_bytes(input.as_bytes()).unwrap();
    setup.forward(IOCTL_UNION_OP, &mut arg).unwrap();

    let sent = setup.host.sent.last().unwrap();
    let sent_in = UnionOpIn::read_from_bytes(&sent.args).unwrap();
    assert_eq!(sent_in.handle, FIRST_ID);
    assert_eq!(sent_in.tail_handle, FIRST_ID + 1);
    assert_eq!((sent_in.data_ptr, sent_in.tail_ptr), (0, 0));
    assert_eq!(sent.segments, [b"hello".to_vec(), b"world!".to_vec()]);

    let out = UnionOpOut::read_from_bytes(&arg.as_bytes()[..size_of::<UnionOpOut>()]).unwrap();
    assert_eq!(out, expected_out, "output arm bytes are preserved");
    let after = UnionOpIn::read_from_bytes(arg.as_bytes()).unwrap();
    assert_eq!(after.data_len, 5);
    assert_eq!(after.tail_handle, obj_b, "non-overlapping handle restored");
    assert_eq!(after.tail_ptr, tail_ptr, "non-overlapping pointer restored");
    assert_eq!(after.tail_len, 6);

    setup.host.fail_next = Some(Errno::EINVAL);
    let mut failed = UnionOp::read_from_bytes(input.as_bytes()).unwrap();
    assert_eq!(
        setup.forward(IOCTL_UNION_OP, &mut failed),
        Err(Errno::EINVAL)
    );
    assert_eq!(
        UnionOpIn::read_from_bytes(failed.as_bytes()).unwrap(),
        input,
        "all input fields are restored on failure"
    );
}

#[test]
fn pointer_tree_marshals_nested_segments_depth_first_and_aligns_on_failure() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let obj_a = setup.create(0);
    let obj_b = setup.create(0);

    let blob0 = setup.write_at(0x100, b"abc");
    let blob1 = setup.write_at(0x120, b"de");
    let blob2 = setup.write_at(0x140, b"fghij");
    let tail = setup.write_at(0x160, b"tail");

    let items0 = setup.write_at(
        0x200,
        &[
            PointerItem {
                tag: 1,
                data_len: 3,
                data: blob0,
            },
            PointerItem {
                tag: 2,
                data_len: 2,
                data: blob1,
            },
        ],
    );
    let items1 = setup.write_at(
        0x280,
        &[PointerItem {
            tag: 3,
            data_len: 5,
            data: blob2,
        }],
    );
    let group0 = setup.write_at(
        0x300,
        &PointerGroup {
            handle: obj_a,
            num_items: 2,
            items: items0,
        },
    );
    let group1 = setup.write_at(
        0x340,
        &PointerGroup {
            handle: obj_b,
            num_items: 1,
            items: items1,
        },
    );
    let groups_ptr = setup.write_at(0x380, &[group0, group1]);

    let original = PointerTree {
        num_groups: 2,
        tail_len: 4,
        groups: groups_ptr,
        tail_blob: tail,
    };
    let mut tree = original;
    setup.forward(IOCTL_POINTER_TREE, &mut tree).unwrap();
    assert_eq!(tree, original, "pointers restored on success");

    let sent = setup.host.sent.last().unwrap();
    let sent_tree = PointerTree::read_from_bytes(&sent.args).unwrap();
    assert_eq!((sent_tree.groups, sent_tree.tail_blob), (0, 0));
    assert_eq!(sent.segments.len(), 7);
    let sent_groups = <[PointerGroup; 2]>::read_from_bytes(&sent.segments[0]).unwrap();
    assert_eq!(
        sent_groups,
        [
            PointerGroup {
                handle: FIRST_ID,
                num_items: 2,
                items: 0,
            },
            PointerGroup {
                handle: FIRST_ID + 1,
                num_items: 1,
                items: 0,
            },
        ]
    );
    let sent_items0 = <[PointerItem; 2]>::read_from_bytes(&sent.segments[1]).unwrap();
    assert_eq!((sent_items0[0].tag, sent_items0[0].data), (1, 0));
    assert_eq!((sent_items0[1].tag, sent_items0[1].data), (2, 0));
    assert_eq!(sent.segments[2], b"abc");
    assert_eq!(sent.segments[3], b"de");
    let sent_items1 = <[PointerItem; 1]>::read_from_bytes(&sent.segments[4]).unwrap();
    assert_eq!((sent_items1[0].tag, sent_items1[0].data), (3, 0));
    assert_eq!(sent.segments[5], b"fghij");
    assert_eq!(sent.segments[6], b"tail");

    setup.host.fail_next = Some(Errno::ENOMEM);
    let mut failed = original;
    assert_eq!(
        setup.forward(IOCTL_POINTER_TREE, &mut failed),
        Err(Errno::ENOMEM)
    );
    assert_eq!(
        failed, original,
        "pointers restored and nested segments consumed cleanly on failure"
    );
}

fn write_record_submit_records(setup: &mut FileVmSetup, obj: u32) -> (u64, u64) {
    let batch_ptr = setup.write_at(
        0x100,
        &[BatchInfo {
            handle: obj,
            pad: 0,
            address: 0x10_0000,
        }],
    );
    let waits_ptr = setup.write_at(
        0x140,
        &[
            SyncPoint {
                handle: 10,
                pad: 0,
                point: 4,
            },
            SyncPoint {
                handle: 11,
                pad: 0,
                point: 5,
            },
            SyncPoint {
                handle: 12,
                pad: 0,
                point: 6,
            },
        ],
    );
    let signal_ptr = setup.write_at(
        0x1C0,
        &[SyncPoint {
            handle: 20,
            pad: 0,
            point: 1,
        }],
    );

    let rec0 = setup.write_at(
        0x200,
        &SubmitRecord {
            kind: RECORD_KIND_BATCH,
            count: 1,
            payload: batch_ptr,
        },
    );
    let rec1 = setup.write_at(
        0x220,
        &SubmitRecord {
            kind: RECORD_KIND_WAIT,
            count: 3,
            payload: waits_ptr,
        },
    );
    let rec2 = setup.write_at(
        0x240,
        &SubmitRecord {
            kind: RECORD_KIND_SIGNAL,
            count: 1,
            payload: signal_ptr,
        },
    );
    let table_ptr = setup.write_at(0x280, &[rec0, rec1, rec2]);
    let signal_only_table = setup.write_at(0x2C0, &[rec2]);
    (table_ptr, signal_only_table)
}

#[test]
fn record_list_exec_handles_syncs_collects_all_waits_and_preserves_union_output() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let queue = setup.queue().unwrap();
    let obj = setup.create(0);

    assert_eq!(
        setup.file.pending.insert(
            11,
            Fence {
                queue: queue_id(7),
                point: NonZeroU64::new(3).unwrap(),
            },
        ),
        None
    );
    assert_eq!(
        setup.file.pending.insert(
            12,
            Fence {
                queue: queue_id(8),
                point: NonZeroU64::new(9).unwrap(),
            },
        ),
        None
    );

    let (table_ptr, _) = write_record_submit_records(&mut setup, obj);
    let seq = 0x0000_0009_0000_0042;
    setup.host.record_submit_seq = seq;

    let input = RecordSubmitIn {
        queue,
        num_records: 3,
        records: table_ptr,
    };
    let mut arg = RecordSubmit::read_from_bytes(input.as_bytes()).unwrap();
    setup.forward(IOCTL_RECORD_SUBMIT, &mut arg).unwrap();

    let sent = setup.host.sent.last().unwrap();
    let sent_in = RecordSubmitIn::read_from_bytes(&sent.args).unwrap();
    assert_eq!(
        (sent_in.queue, sent_in.num_records, sent_in.records),
        (queue, 2, 0)
    );
    assert_eq!(sent.segments.len(), 3);
    let sent_recs = <[SubmitRecord; 2]>::read_from_bytes(&sent.segments[0]).unwrap();
    assert_eq!(
        sent_recs,
        [
            SubmitRecord {
                kind: RECORD_KIND_BATCH,
                count: 1,
                payload: 0,
            },
            SubmitRecord {
                kind: RECORD_KIND_WAIT,
                count: 2,
                payload: 0,
            },
        ]
    );
    let sent_batch = <[BatchInfo; 1]>::read_from_bytes(&sent.segments[1]).unwrap();
    assert_eq!(sent_batch[0].handle, FIRST_ID);
    let sent_waits = <[SyncPoint; 2]>::read_from_bytes(&sent.segments[2]).unwrap();
    assert_eq!(
        sent_waits,
        [
            SyncPoint {
                handle: 7,
                pad: 0,
                point: 3,
            },
            SyncPoint {
                handle: 8,
                pad: 0,
                point: 9,
            },
        ]
    );
    assert_eq!(setup.file.waited, [(10, Some(4))]);
    assert_eq!(setup.file.signalled, [(20, Some(1))]);
    assert_eq!(
        setup.file.signalled_with,
        Some(Submitted::Running {
            session: CREATOR,
            fence: Fence {
                queue: queue_id(QUEUE),
                point: NonZeroU64::new(POINT).unwrap(),
            },
        })
    );

    let out = RecordSubmitOut::read_from_bytes(&arg.as_bytes()[..8]).unwrap();
    assert_eq!(out.seq, seq, "union output scalar preserved");
    let after = RecordSubmitIn::read_from_bytes(arg.as_bytes()).unwrap();
    assert_eq!(after.records, table_ptr, "non-overlapping pointer restored");
}

#[test]
fn record_list_exec_handles_all_sync_submission_and_restores_input_on_failure() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let queue = setup.queue().unwrap();
    let obj = setup.create(0);
    let (table_ptr, signal_only_table) = write_record_submit_records(&mut setup, obj);

    let seq = 0x0000_0005_0000_0099;
    setup.host.record_submit_seq = seq;
    let signal_only_in = RecordSubmitIn {
        queue,
        num_records: 1,
        records: signal_only_table,
    };
    let mut signal_only = RecordSubmit::read_from_bytes(signal_only_in.as_bytes()).unwrap();
    setup
        .forward(IOCTL_RECORD_SUBMIT, &mut signal_only)
        .unwrap();
    let sent = setup.host.sent.last().unwrap();
    assert_eq!(sent.segments, Vec::<Vec<u8>>::new());
    let out = RecordSubmitOut::read_from_bytes(&signal_only.as_bytes()[..8]).unwrap();
    assert_eq!(out.seq, seq);
    assert_eq!(
        RecordSubmitIn::read_from_bytes(signal_only.as_bytes())
            .unwrap()
            .records,
        signal_only_table
    );

    setup.host.fail_next = Some(Errno::ENOMEM);
    let input = RecordSubmitIn {
        queue,
        num_records: 3,
        records: table_ptr,
    };
    let mut failed = RecordSubmit::read_from_bytes(input.as_bytes()).unwrap();
    assert_eq!(
        setup.forward(IOCTL_RECORD_SUBMIT, &mut failed),
        Err(Errno::ENOMEM)
    );
    assert_eq!(
        RecordSubmitIn::read_from_bytes(failed.as_bytes()).unwrap(),
        input
    );
}
