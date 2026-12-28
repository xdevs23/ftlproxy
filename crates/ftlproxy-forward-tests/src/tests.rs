// SPDX-License-Identifier: GPL-3.0-only

use core::convert::Infallible;
use core::num::NonZeroU64;
use core::ops::Deref;
use std::collections::BTreeMap;

use ftlproxy_core::driver::DriverState;
use ftlproxy_core::rewrite::ClockId;
use ftlproxy_core::walk::{
    CallerMemory, Completion, DeviceFact, FactObject, MemoryObject, ObjectFact, Queue,
};
use ftlproxy_guest::wait::{Slept, Target, WatchState};
use ftlproxy_guest::{
    Backend, CallerObject, Facts, Fault, File, NewObject, Submitted, UserMemory, Vm, VmMap, Wait,
    Waits, forward,
};
use ftlproxy_vm::{Bindings, Mapping};

use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::session::WatchId;
use ftlproxy_wire::session::{Executed, Fence, ObjectId, QueueId, SessionVm};
use ftlproxy_wire::{
    Buffer, Called, Errno, OutOfMemory, Reply, Request, RequestId, SessionId, SessionObject,
};
use ftlproxy_xe::Xe;
use ftlproxy_xe::nr::DEVICE_QUERY;
use ftlproxy_xe::nr::WAIT_USER_FENCE;
use zerocopy::{FromBytes, IntoBytes};

pub(crate) const GUEST_PAGE_SIZE: NonZeroU64 = NonZeroU64::new(0x1000).unwrap();
const GUEST_RAM: u64 = 8 << 30;
const GUEST_RAM_USED: u64 = 4096;
const HOST_DELTA: u64 = 30;

fn region(mem_class: u32, instance: u16, total_size: u64) -> DrmXeMemRegion {
    DrmXeMemRegion {
        mem_class: narrow(mem_class),
        instance,
        min_page_size: 4096,
        total_size,
        used: 1 << 20,
        ..Default::default()
    }
}

fn host_regions() -> [DrmXeMemRegion; 2] {
    [
        region(DRM_XE_MEM_REGION_CLASS_SYSMEM, 0, 64 << 30),
        region(DRM_XE_MEM_REGION_CLASS_VRAM, 1, 12 << 30),
    ]
}

fn xe_data(query: u32, sent: Option<&[u8]>) -> Result<Vec<u8>, Errno> {
    match query {
        DRM_XE_DEVICE_QUERY_MEM_REGIONS => {
            let mut data = [2u32, 0].as_bytes().to_vec();
            data.extend_from_slice(host_regions().as_bytes());
            Ok(data)
        }
        DRM_XE_DEVICE_QUERY_ENGINE_CYCLES => {
            let mut cycles = sent.map_or_else(Default::default, |sent| {
                DrmXeQueryEngineCycles::read_from_bytes(sent).unwrap()
            });
            cycles.engine_cycles = 777;
            cycles.cpu_timestamp = 5_000_000_000_000;
            cycles.cpu_delta = HOST_DELTA;
            cycles.width = 64;
            Ok(cycles.as_bytes().to_vec())
        }
        DRM_XE_DEVICE_QUERY_UC_FW_VERSION => {
            let mut version = sent.map_or_else(Default::default, |sent| {
                DrmXeQueryUcFwVersion::read_from_bytes(sent).unwrap()
            });
            if u32::from(version.uc_type) == XE_QUERY_UC_TYPE_HUC {
                return Err(Errno::ENODEV);
            }
            (version.major_ver, version.minor_ver, version.patch_ver) = (70, 44, 1);
            Ok(version.as_bytes().to_vec())
        }
        _ => unreachable!("the tests use no other query"),
    }
}

type Break = fn(&mut Vec<u8>, &mut Vec<u8>);

#[derive(Default)]
struct Host {
    sessions: usize,
    calls: usize,
    failure: Option<Errno>,
    broken: Option<Break>,
    request: Vec<u8>,
    reply: Vec<u8>,
}

impl Backend for Host {
    fn session(&mut self) -> Result<SessionId, Errno> {
        self.sessions += 1;
        Ok(SessionId(4))
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        reply_len: usize,
        wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        assert_eq!(
            wait,
            Wait::Interruptible,
            "a query changes nothing on the host"
        );
        self.calls += 1;
        self.request.clear();
        request
            .encode(RequestId(self.calls as u64), &mut self.request)
            .unwrap();
        let (id, Request::Call(call)) = Request::decode(&mut self.request).unwrap() else {
            panic!("only calls reach this host");
        };
        assert_eq!((call.session, call.nr), (SessionId(4), DEVICE_QUERY));
        self.reply.clear();
        if let Some(errno) = self.failure {
            Reply::<&[u8]>::Failed(errno)
                .encode(id, &mut self.reply)
                .unwrap();
            return Ok(Reply::decode(&mut self.reply).unwrap().1);
        }
        let mut args = DrmXeDeviceQuery::read_from_bytes(call.args).unwrap();
        assert_eq!(args.data, 0, "a pointer reached the host");
        let sent: Vec<&mut [u8]> = Segments::new(call.segments)
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(sent.len() <= 1);

        let size = args.size;
        let mut segments = Vec::new();
        let result = xe_data(args.query, sent.first().map(|sent| &**sent)).and_then(|data| {
            match size {
                0 => args.size = u32::try_from(data.len()).unwrap(),
                _ if size as usize == data.len() => segment::push(&mut segments, size)
                    .unwrap()
                    .copy_from_slice(&data),
                _ => return Err(Errno::EINVAL),
            }
            Ok(())
        });
        let mut returned_args = args.as_bytes().to_vec();
        if let (Some(broken), Ok(())) = (self.broken, result) {
            broken(&mut returned_args, &mut segments);
        }

        let called = Called {
            result: result.map(|()| &segments[..]),
            args: &returned_args[..],
        };
        let executed = Executed {
            called,
            fence: None,
            banned_queue: None,
        };
        Reply::Called(executed).encode(id, &mut self.reply).unwrap();
        assert!(
            self.broken.is_some() || self.reply.len() <= reply_len,
            "the reply outgrows its buffer"
        );
        Ok(Reply::decode(&mut self.reply).unwrap().1)
    }

    fn wake(&mut self) {
        unreachable!("a query writes no user fence")
    }
}

impl Waits for Host {
    fn opened(&mut self) -> Result<Option<SessionId>, Errno> {
        Ok(None)
    }

    fn woken(&mut self) -> u64 {
        0
    }

    fn sleep(&mut self, _: u64, _: u64) -> Slept {
        unreachable!("the user fence holds")
    }

    fn ticks(&mut self, timeout: i64, _: bool) -> u64 {
        timeout.unsigned_abs()
    }

    fn mapped(&mut self, _: u64) -> Option<(SessionObject, u64)> {
        None
    }

    fn watch(&mut self, _: Target) -> Result<WatchId, Errno> {
        unreachable!("no mapping covers the user fence")
    }

    fn state(&mut self, _: SessionId, _: WatchId) -> Option<WatchState> {
        unreachable!("no mapping covers the user fence")
    }

    fn cancel(&mut self, _: SessionId, _: WatchId) {
        unreachable!("no mapping covers the user fence")
    }
}

pub(crate) struct Vms<O = ObjectId>(BTreeMap<SessionVm, Vm<Vec<Mapping<O>>>>);

impl<O> Default for Vms<O> {
    fn default() -> Self {
        Vms(BTreeMap::new())
    }
}

impl<O> Deref for Vms<O> {
    type Target = BTreeMap<SessionVm, Vm<Vec<Mapping<O>>>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<O: Clone + PartialEq> VmMap for Vms<O> {
    type Mappings = Vec<Mapping<O>>;

    fn get(&mut self, vm: SessionVm) -> Option<&mut Vm<Vec<Mapping<O>>>> {
        self.0.get_mut(&vm)
    }

    fn reserve(&mut self) -> Result<(), OutOfMemory> {
        Ok(())
    }

    fn insert(&mut self, vm: SessionVm, completion: Completion) -> Result<(), OutOfMemory> {
        let bindings = Bindings::new(Vec::new());
        let record = Vm {
            completion,
            bind_queue: None,
            bindings,
        };
        assert!(self.0.insert(vm, record).is_none(), "{vm:?} is new");
        Ok(())
    }

    fn remove(&mut self, vm: SessionVm) {
        let _absent_vm_is_a_no_op_as_in_the_guest_module = self.0.remove(&vm);
    }
}

struct Empty(Vms);

impl File for Empty {
    type Vms = Vms;
    type Pinned = Infallible;

    fn vms<R>(&mut self, f: impl FnOnce(&mut Vms) -> R) -> R {
        f(&mut self.0)
    }

    fn serialize(&mut self) -> Result<(), Errno> {
        unreachable!("a query changes no VM")
    }

    fn object(&mut self, _: u32) -> Result<ObjectId, Errno> {
        unreachable!("a query names no object")
    }

    fn held(&mut self, _: ObjectId) -> Option<ObjectId> {
        unreachable!("a query names no object")
    }

    fn allocate<B: Buffer>(&mut self, _: NewObject, _: &mut B) -> Result<(), Errno> {
        unreachable!("a query creates no object")
    }

    fn created(&mut self, _: ObjectId) {
        unreachable!("a query creates no object")
    }

    fn caller_memory<B: Buffer>(
        &mut self,
        _: CallerMemory,
        _: &mut B,
    ) -> Result<CallerObject<Infallible>, Errno> {
        unreachable!("a query binds no memory")
    }

    fn memory_created(
        &mut self,
        pinned: Infallible,
        _: SessionId,
        _: ObjectId,
    ) -> Result<(), Errno> {
        match pinned {}
    }

    fn caller_object(&mut self, _: CallerMemory) -> Option<MemoryObject> {
        unreachable!("a query binds no memory")
    }

    fn driver_state(&mut self) -> DriverState {
        unreachable!("a query creates no object")
    }

    fn set_driver_state(&mut self, _: DriverState) {
        unreachable!("a query creates no object")
    }

    fn handle(&mut self) -> Result<u32, Errno> {
        unreachable!("a query creates no object")
    }

    fn object_fact(&mut self, _: FactObject, _: ObjectFact) -> Result<u64, Errno> {
        unreachable!("a query does not refer to an object")
    }

    fn device_fact(&mut self, _: DeviceFact) -> Result<u32, Errno> {
        unreachable!("a query names no fact of the device")
    }

    fn character_file(&mut self, _: u32) -> Result<Option<SessionId>, Errno> {
        unreachable!("a query does not refer to a file")
    }

    fn queue(&mut self, _: QueueId) -> Result<Queue, Errno> {
        Err(Errno::ENOENT)
    }

    fn queue_banned(&mut self, _: QueueId) -> Result<bool, Errno> {
        Err(Errno::ENOENT)
    }

    fn ban_queue(&mut self, _: QueueId) {
        unreachable!("a query bans no queue")
    }

    fn reserve_queue(&mut self) -> Result<(), Errno> {
        unreachable!("a query creates no queue")
    }

    fn add_queue(&mut self, _: QueueId, _: Queue) -> Result<(), Errno> {
        unreachable!("a query creates no queue")
    }

    fn add_bind_queue(&mut self, _: QueueId) -> Result<(), Errno> {
        unreachable!("a query creates no VM")
    }

    fn idle(&mut self, _: QueueId) -> Result<(), Errno> {
        unreachable!("a query destroys no queue")
    }

    fn wait_fence(&mut self, _: Fence) -> Result<(), Errno> {
        unreachable!("a query waits for no fence")
    }

    fn remove_queue(&mut self, _: QueueId) {
        unreachable!("a query destroys no queue")
    }

    fn host_fence(&mut self, _: u32, _: Option<u64>) -> Result<Option<Fence>, Errno> {
        unreachable!("a query waits for nothing")
    }

    fn wait(&mut self, _: u32, _: Option<u64>) -> Result<(), Errno> {
        unreachable!("a query waits for nothing")
    }

    fn signal(&mut self, _: u32, _: Option<u64>) -> Result<(), Errno> {
        unreachable!("a query signals nothing")
    }

    fn reserve_proxy(&mut self) -> Result<(), Errno> {
        unreachable!("a query signals nothing")
    }

    fn signal_all(&mut self, _: Submitted) -> Result<(), Errno> {
        Ok(())
    }
}

pub(crate) struct Memory(pub(crate) Vec<u8>);

pub(crate) const BASE: u64 = 0x10_0000;

impl Memory {
    fn range(&mut self, addr: u64, len: usize) -> Result<&mut [u8], Fault> {
        let start = usize::try_from(addr.checked_sub(BASE).ok_or(Fault)?).unwrap();
        self.0.get_mut(start..start + len).ok_or(Fault)
    }
}

impl UserMemory for Memory {
    fn read(&mut self, addr: u64, bytes: &mut [u8]) -> Result<(), Fault> {
        bytes.copy_from_slice(self.range(addr, bytes.len())?);
        Ok(())
    }

    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.range(addr, bytes.len())?.copy_from_slice(bytes);
        Ok(())
    }

    fn accessible(&self, addr: u64, len: usize) -> Result<(), Fault> {
        let start = addr.checked_sub(BASE).ok_or(Fault)?;
        let end = start.checked_add(len as u64).ok_or(Fault)?;
        (end <= self.0.len() as u64).then_some(()).ok_or(Fault)
    }
}

pub(crate) struct Guest {
    pub(crate) now: u64,
    pub(crate) page_size: NonZeroU64,
}

impl Facts for Guest {
    fn page_size(&self) -> NonZeroU64 {
        self.page_size
    }

    fn ram(&self) -> u64 {
        GUEST_RAM
    }

    fn ram_used(&self) -> u64 {
        GUEST_RAM_USED
    }

    fn clock(&mut self, clock: ClockId) -> Result<u64, Errno> {
        if clock != ClockId::Monotonic {
            return Err(Errno::EINVAL);
        }
        self.now += 100;
        Ok(self.now)
    }
}

struct Setup {
    host: Host,
    memory: Memory,
    guest: Guest,
}

impl Setup {
    fn new(memory: &[u8]) -> Setup {
        Setup {
            host: Host::default(),
            memory: Memory(memory.to_vec()),
            guest: Guest {
                now: 0,
                page_size: GUEST_PAGE_SIZE,
            },
        }
    }

    fn forward<T: FromBytes + IntoBytes>(&mut self, nr: u32, args: &mut T) -> Result<(), Errno> {
        let Setup {
            host,
            memory,
            guest,
        } = self;
        let mut file = Empty(Vms::default());
        let args = args.as_mut_bytes();
        forward::<_, _, _, _, Vec<u8>>(&Xe, host, &mut file, memory, guest, nr, args)
    }
}

fn query(query: u32) -> DrmXeDeviceQuery {
    DrmXeDeviceQuery {
        query,
        data: BASE,
        ..Default::default()
    }
}

#[test]
fn mem_regions_returns_its_size_then_the_guest_view_of_system_memory() {
    let mut setup = Setup::new(&[0; 184]);
    let mut args = query(DRM_XE_DEVICE_QUERY_MEM_REGIONS);
    setup.forward(DEVICE_QUERY, &mut args).unwrap();
    assert_eq!((args.size, args.data), (184, BASE));
    assert_eq!(setup.memory.0, [0; 184], "a size query writes no data");

    setup.forward(DEVICE_QUERY, &mut args).unwrap();
    let [mut sysmem, vram] = host_regions();
    (sysmem.total_size, sysmem.used) = (GUEST_RAM, GUEST_RAM_USED);
    let mut expected = [2u32, 0].as_bytes().to_vec();
    expected.extend_from_slice([sysmem, vram].as_bytes());
    assert_eq!(setup.memory.0, expected);
}

#[test]
fn engine_cycles_sends_its_input_and_returns_the_guest_clock() {
    let input = DrmXeQueryEngineCycles {
        eci: DrmXeEngineClassInstance {
            engine_class: narrow(DRM_XE_ENGINE_CLASS_RENDER),
            ..Default::default()
        },
        clockid: ClockId::Monotonic.id(),
        ..Default::default()
    };
    let mut setup = Setup::new(input.as_bytes());
    let mut args = query(DRM_XE_DEVICE_QUERY_ENGINE_CYCLES);
    setup.forward(DEVICE_QUERY, &mut args).unwrap();
    assert_eq!(args.size, 40);
    assert_eq!(setup.guest.now, 0, "a size query reads no clock");

    setup.forward(DEVICE_QUERY, &mut args).unwrap();
    let cycles = DrmXeQueryEngineCycles::read_from_bytes(&setup.memory.0).unwrap();
    assert_eq!(
        (cycles.cpu_timestamp, cycles.cpu_delta),
        (150, HOST_DELTA + 50)
    );
    assert_eq!((cycles.engine_cycles, cycles.width), (777, 64));
    assert_eq!(
        (cycles.eci.engine_class, cycles.clockid),
        (input.eci.engine_class, ClockId::Monotonic.id())
    );
}

#[test]
fn engine_cycles_with_a_clock_that_xe_or_the_guest_lacks_is_refused_before_sending() {
    for clockid in [99, ClockId::Tai.id()] {
        let input = DrmXeQueryEngineCycles {
            clockid,
            ..Default::default()
        };
        let mut setup = Setup::new(input.as_bytes());
        let mut args = query(DRM_XE_DEVICE_QUERY_ENGINE_CYCLES);
        args.size = 40;
        assert_eq!(setup.forward(DEVICE_QUERY, &mut args), Err(Errno::EINVAL));
        assert_eq!(setup.host.calls, 0);
    }
}

#[test]
fn uc_fw_version_sends_the_firmware_type() {
    let guc = DrmXeQueryUcFwVersion {
        uc_type: narrow(XE_QUERY_UC_TYPE_GUC_SUBMISSION),
        ..Default::default()
    };
    let mut setup = Setup::new(guc.as_bytes());
    let mut args = query(DRM_XE_DEVICE_QUERY_UC_FW_VERSION);
    args.size = 32;
    setup.forward(DEVICE_QUERY, &mut args).unwrap();
    let version = DrmXeQueryUcFwVersion::read_from_bytes(&setup.memory.0).unwrap();
    assert_eq!(
        (version.major_ver, version.minor_ver, version.patch_ver),
        (70, 44, 1)
    );
}

#[test]
fn a_failed_query_returns_its_error_and_writes_no_data() {
    let huc = DrmXeQueryUcFwVersion {
        uc_type: narrow(XE_QUERY_UC_TYPE_HUC),
        ..Default::default()
    };
    let mut setup = Setup::new(huc.as_bytes());
    let mut args = query(DRM_XE_DEVICE_QUERY_UC_FW_VERSION);
    args.size = 32;
    assert_eq!(setup.forward(DEVICE_QUERY, &mut args), Err(Errno::ENODEV));
    assert_eq!(setup.memory.0, huc.as_bytes());
}

#[test]
fn a_size_other_than_the_reported_one_fails_after_asking_for_it() {
    for size in [100, u32::MAX] {
        let mut setup = Setup::new(&[0; 184]);
        let mut args = query(DRM_XE_DEVICE_QUERY_MEM_REGIONS);
        args.size = size;
        assert_eq!(setup.forward(DEVICE_QUERY, &mut args), Err(Errno::EINVAL));
        assert_eq!(setup.host.calls, 1, "only the call that asks for the size");
        assert_eq!(setup.memory.0, [0; 184]);
    }
}

#[test]
fn calls_that_xe_refuses_never_leave_the_guest() {
    let mut setup = Setup::new(&[]);
    let mut extended = query(DRM_XE_DEVICE_QUERY_ENGINES);
    extended.extensions = 1;
    assert_eq!(
        setup.forward(DEVICE_QUERY, &mut extended),
        Err(Errno::EINVAL)
    );
    let mut reserved = query(DRM_XE_DEVICE_QUERY_ENGINES);
    reserved.reserved[1] = 1;
    assert_eq!(
        setup.forward(DEVICE_QUERY, &mut reserved),
        Err(Errno::EINVAL)
    );
    let mut unknown = query(11);
    assert_eq!(
        setup.forward(DEVICE_QUERY, &mut unknown),
        Err(Errno::EINVAL)
    );
    let mut wrong_size = query(DRM_XE_DEVICE_QUERY_ENGINE_CYCLES);
    wrong_size.size = 39;
    assert_eq!(
        setup.forward(DEVICE_QUERY, &mut wrong_size),
        Err(Errno::EINVAL)
    );
    let mut unregistered = query(DRM_XE_DEVICE_QUERY_ENGINES);
    assert_eq!(
        setup.forward(DEVICE_QUERY + 1, &mut unregistered),
        Err(Errno::EINVAL)
    );
    assert_eq!((setup.host.sessions, setup.host.calls), (0, 0));
}

#[test]
fn data_outside_the_process_faults() {
    let mut setup = Setup::new(&[0; 16]);
    let mut out = query(DRM_XE_DEVICE_QUERY_MEM_REGIONS);
    out.size = 184;
    assert_eq!(setup.forward(DEVICE_QUERY, &mut out), Err(Errno::EFAULT));
    assert_eq!(
        setup.host.calls, 2,
        "out data faults when it returns, after the call that asks for its size"
    );

    let mut in_out = query(DRM_XE_DEVICE_QUERY_ENGINE_CYCLES);
    in_out.size = 40;
    assert_eq!(setup.forward(DEVICE_QUERY, &mut in_out), Err(Errno::EFAULT));
    assert_eq!(setup.host.calls, 2, "in data faults before it is sent");
}

#[test]
fn a_request_the_host_cannot_run_fails_with_its_error() {
    let mut setup = Setup::new(&[]);
    setup.host.failure = Some(Errno::ECANCELED);
    let mut args = query(DRM_XE_DEVICE_QUERY_ENGINES);
    let before = args;
    assert_eq!(
        setup.forward(DEVICE_QUERY, &mut args),
        Err(Errno::ECANCELED)
    );
    assert_eq!(args.as_bytes(), before.as_bytes());
}

#[test]
fn a_broken_reply_fails_and_keeps_the_callers_struct() {
    let short_data: Break = |_, segments| {
        segments.clear();
        segment::append(segments, &[0; 31]).unwrap();
    };
    let extra_segment: Break = |_, segments| segment::append(segments, &[0]).unwrap();
    let no_segment: Break = |_, segments| segments.clear();
    let short_args: Break = |args, _| args.truncate(32);
    let long_args: Break = |args, _| args.extend_from_slice(&[0; 8]);
    for broken in [short_data, extra_segment, no_segment, short_args, long_args] {
        let guc = DrmXeQueryUcFwVersion {
            uc_type: narrow(XE_QUERY_UC_TYPE_GUC_SUBMISSION),
            ..Default::default()
        };
        let mut setup = Setup::new(guc.as_bytes());
        setup.host.broken = Some(broken);
        let mut args = query(DRM_XE_DEVICE_QUERY_UC_FW_VERSION);
        args.size = 32;
        let before = args;
        assert_eq!(setup.forward(DEVICE_QUERY, &mut args), Err(Errno::EIO));
        assert_eq!(args.as_bytes(), before.as_bytes());
    }
}

#[test]
fn a_wait_for_a_user_fence_runs_in_the_guest_and_returns_the_time_left() {
    let mut setup = Setup::new(7u64.as_bytes());
    let mut wait = DrmXeWaitUserFence {
        addr: BASE,
        op: narrow(DRM_XE_UFENCE_WAIT_OP_EQ),
        value: 7,
        mask: u64::MAX,
        timeout: 1000,
        ..Default::default()
    };
    let nr = WAIT_USER_FENCE;
    setup.forward(nr, &mut wait).unwrap();
    assert_eq!(wait.timeout, 900);
    assert_eq!(setup.host.calls, 0);
}

#[test]
fn a_wait_on_a_queue_that_the_file_lacks_fails_without_a_host_call() {
    let mut setup = Setup::new(7u64.as_bytes());
    let mut wait = DrmXeWaitUserFence {
        addr: BASE,
        op: narrow(DRM_XE_UFENCE_WAIT_OP_EQ),
        value: 7,
        mask: u64::MAX,
        timeout: 1000,
        exec_queue_id: 1,
        ..Default::default()
    };
    let before = wait;
    let nr = WAIT_USER_FENCE;
    assert_eq!(setup.forward(nr, &mut wait), Err(Errno::ENOENT));
    assert_eq!((setup.host.sessions, setup.host.calls), (0, 0));
    assert_eq!(setup.guest.now, 0, "the lookup comes before any clock read");
    assert_eq!(wait.as_bytes(), before.as_bytes());
}
