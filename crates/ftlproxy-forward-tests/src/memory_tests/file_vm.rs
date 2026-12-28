// SPDX-License-Identifier: GPL-3.0-only

//! The guest half of a driver whose files each own one implicit VM, which its queues and its binds
//! use without naming it: the stand-in driver.

use core::num::NonZeroU64;

use ftlproxy_core::driver::Driver;
use ftlproxy_core::walk::{Completion, DriverQueueState, Queue};
use ftlproxy_file_vm_stand_in::StandIn;
use ftlproxy_file_vm_stand_in::uapi::{
    GEM_CREATE_HOST, GEM_CREATE_VM_PRIVATE, GemCreate, GemInfo, IOCTL_ASYNC_VA, IOCTL_GEM_CREATE,
    IOCTL_GEM_INFO, IOCTL_MESSAGE, IOCTL_QUEUE_CREATE, IOCTL_QUEUE_DESTROY,
    IOCTL_QUEUE_WITH_OBJECT_CREATE, IOCTL_RECORD_SUBMIT, IOCTL_SPLIT_SUBMIT, IOCTL_SUBMIT,
    IOCTL_UNION_OP, IOCTL_VA, Message, QueueCreate, QueueDestroy, QueueWithObjectCreate,
    RecordSubmitOut, SYNC_SIGNAL, Submit, SyncEntry, UnionOpOut, VA_OP_MAP, VA_OP_UNMAP, Va, VaOp,
};
use ftlproxy_guest::share::{Exporting, Liveness};
use ftlproxy_guest::wait::{Slept, Target, WatchState};
use ftlproxy_guest::{Backend, Submitted, UserMemory, Wait, Waits, enter_file_vm, forward};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{Executed, Fence, ObjectId, QueueId, SessionVm, WatchId};
use ftlproxy_wire::{Called, Errno, Reply, Request, RequestId, SessionId, SessionObject};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::file::GuestFile;
use super::{BIND_POINT, BIND_QUEUE, CREATOR, FIRST_ID, POINT, QUEUE, id, queue_id};
use crate::tests::{BASE, GUEST_PAGE_SIZE, Guest, Memory};

mod bind_queue;
mod caller_sized;
mod nested_arguments;
mod object_facts;
mod queue_with_object;
mod record_lists;
mod split_limits;
mod split_submissions;

/// A call of the guest that reached the host: its command and its argument struct.
struct Sent {
    nr: u32,
    args: Vec<u8>,
    segments: Vec<Vec<u8>>,
}

const HOST_GPU_PAGE: u64 = 0x1_0000;

const HOST_MAP_OFFSET: u64 = 0xdead_0000_0000;

#[derive(Default)]
struct StandInHost {
    sent: Vec<Sent>,
    objects: u32,
    request: Vec<u8>,
    reply: Vec<u8>,
    fail_next: Option<Errno>,
    union_out: Option<UnionOpOut>,
    record_submit_seq: u64,
    short_reply: bool,
    bind_queue: Option<QueueId>,
    bind_queue_requests: usize,
    bind_queue_refused: Option<Errno>,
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
        let (id, request) = Request::decode(&mut self.request).unwrap();
        let call = match request {
            Request::Call(call) => call,
            Request::DefaultBindQueue { session, vm } => {
                assert_eq!((session, vm), (CREATOR, SessionVm::OfFile));
                let reply = self.default_bind_queue();
                self.reply.clear();
                reply.encode(id, &mut self.reply).unwrap();
                return Ok(Reply::decode(&mut self.reply).unwrap().1);
            }
            _ => panic!("this host receives only calls and requests for the default bind queue"),
        };
        let mut args = call.args.to_vec();
        let nr = call.nr;
        if nr == ioc_nr(IOCTL_MESSAGE) {
            args[size_of::<Message>()..].reverse();
        }
        self.sent.push(Sent {
            nr,
            args: call.args.to_vec(),
            segments: Segments::new(call.segments)
                .map(|segment| segment.unwrap().to_vec())
                .collect(),
        });
        if nr == ioc_nr(IOCTL_GEM_INFO) {
            let info = GemInfo::mut_from_bytes(&mut args).unwrap();
            info.size = HOST_GPU_PAGE;
            info.map_offset = HOST_MAP_OFFSET;
        }
        let result = if let Some(errno) = self.fail_next.take() {
            Err(errno)
        } else if nr == ioc_nr(IOCTL_ASYNC_VA) && self.bind_queue.is_none() {
            Err(Errno::EINVAL)
        } else {
            if nr == ioc_nr(IOCTL_GEM_CREATE) {
                let create = GemCreate::mut_from_bytes(&mut args).unwrap();
                create.handle = FIRST_ID + self.objects;
                create.size = create.size.next_multiple_of(HOST_GPU_PAGE);
                create.map_offset = HOST_MAP_OFFSET;
                self.objects += 1;
            } else if nr == ioc_nr(IOCTL_QUEUE_CREATE) {
                QueueCreate::mut_from_bytes(&mut args).unwrap().queue = QUEUE;
            } else if nr == ioc_nr(IOCTL_QUEUE_WITH_OBJECT_CREATE) {
                let create = QueueWithObjectCreate::mut_from_bytes(&mut args).unwrap();
                create.queue = QUEUE;
                create.object = FIRST_ID + self.objects;
                self.objects += 1;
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
        let fence = result.is_ok().then(|| self.fence_for(nr)).flatten();
        let executed = Executed {
            called: Called {
                result,
                args: if self.short_reply {
                    &args[..args.len() - 1]
                } else {
                    &args[..]
                },
            },
            fence,
            banned_queue: None,
        };
        self.reply.clear();
        Reply::Called(executed).encode(id, &mut self.reply).unwrap();
        Ok(Reply::decode(&mut self.reply).unwrap().1)
    }

    fn wake(&mut self) {}
}

impl StandInHost {
    fn fence_for(&self, nr: u32) -> Option<Fence> {
        let (queue, point) = if nr == ioc_nr(IOCTL_ASYNC_VA) {
            (self.bind_queue?, BIND_POINT)
        } else if [IOCTL_SUBMIT, IOCTL_RECORD_SUBMIT, IOCTL_SPLIT_SUBMIT]
            .iter()
            .any(|command| nr == ioc_nr(*command))
        {
            (queue_id(QUEUE), POINT)
        } else {
            return None;
        };
        Some(Fence {
            queue,
            point: NonZeroU64::new(point).unwrap(),
        })
    }

    fn default_bind_queue(&mut self) -> Reply<&'static [u8]> {
        self.bind_queue_requests += 1;
        if let Some(errno) = self.bind_queue_refused {
            return Reply::Failed(errno);
        }
        let queue = *self.bind_queue.get_or_insert(queue_id(BIND_QUEUE));
        Reply::DefaultBindQueue { queue }
    }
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

/// A guest file of the driver `D`, opened as the forwarder opens one, with a host that runs the
/// calls as the host half of the stand-in driver.
struct FileVmSetup<D = StandIn> {
    driver: D,
    host: StandInHost,
    file: GuestFile,
    memory: Memory,
}

impl FileVmSetup {
    fn new(file_vm: Option<Completion>) -> FileVmSetup {
        FileVmSetup::of_driver(StandIn::new(file_vm))
    }
}

impl<D: Driver> FileVmSetup<D> {
    fn of_driver(driver: D) -> FileVmSetup<D> {
        let mut file = GuestFile::default();
        enter_file_vm(&driver, &mut file.vms).unwrap();
        FileVmSetup {
            driver,
            host: StandInHost::default(),
            file,
            memory: Memory(vec![0; 0x1000]),
        }
    }

    fn forward<T: IntoBytes + FromBytes + ?Sized>(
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
        self.file.end_call();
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
            map_offset: 0,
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
