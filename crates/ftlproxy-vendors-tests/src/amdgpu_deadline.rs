// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::fs::File;
use std::num::NonZeroU64;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::slice;
use std::sync::{Arc, Mutex, mpsc};

use ftlproxy_amdgpu::{Amdgpu, DRIVER_NAME, nr};
use ftlproxy_core::driver::DriverState;
use ftlproxy_core::rewrite::ClockId;
use ftlproxy_core::walk::{
    CallerMemory, Completion, DeviceFact, FactObject, MemoryObject, ObjectFact, Queue, Registry,
};
use ftlproxy_exec_local::{LocalSession, NodeFile, SessionTables};
use ftlproxy_executor::Session;
use ftlproxy_guest::wait::{Slept, Target, WatchState};
use ftlproxy_guest::{
    Backend, CallerObject, Facts, Fault, File as GuestFile, Marshal, NewObject, Object, Pass,
    Submitted, Unmarshal, UserMemory, Vm, VmMap, Wait, Waits, forward,
};
use ftlproxy_host_driver::{DeviceFile, Mapped, Node, page_size};
use ftlproxy_uapi::ioc_size;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_GEM_DOMAIN_VRAM, AMDGPU_GEM_METADATA_OP_GET_METADATA, DRM_IOCTL_AMDGPU_GEM_CREATE,
    DRM_IOCTL_AMDGPU_GEM_METADATA, DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE, DrmAmdgpuCs, DrmAmdgpuCsIn,
    DrmAmdgpuGemCreate, DrmAmdgpuGemCreateIn, DrmAmdgpuGemCreateOut, DrmAmdgpuGemMetadata,
    DrmAmdgpuGemWaitIdle, DrmAmdgpuGemWaitIdleIn, DrmAmdgpuGemWaitIdleOut,
};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_vm::Mapping;
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{Fence, ObjectId, QueueId, SessionEvent, SessionVm, WatchId};
use ftlproxy_wire::{Buffer, Errno, OutOfMemory, Reply, Request, SessionId, SessionObject};
use zerocopy::{FromBytes, FromZeros, IntoBytes};

struct FakeNode {
    seen_timeouts: Mutex<Vec<u64>>,
}

impl FakeNode {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seen_timeouts: Mutex::new(Vec::new()),
        })
    }
}

impl DeviceFile for FakeNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: `LocalSession` passes argument buffers sized by `ioc_size(cmd)`.
        let bytes = unsafe { slice::from_raw_parts_mut(arg.cast::<u8>(), ioc_size(cmd)) };
        match cmd {
            DRM_IOCTL_AMDGPU_GEM_CREATE => {
                let out = DrmAmdgpuGemCreateOut {
                    handle: 500,
                    pad: 0,
                };
                bytes[..size_of::<DrmAmdgpuGemCreateOut>()].copy_from_slice(out.as_bytes());
                Ok(())
            }
            DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE => {
                let input = DrmAmdgpuGemWaitIdleIn::read_from_bytes(bytes).unwrap();
                assert_eq!(input.handle, 500);
                self.seen_timeouts.lock().unwrap().push(input.timeout);
                let out = DrmAmdgpuGemWaitIdleOut {
                    status: 0,
                    domain: AMDGPU_GEM_DOMAIN_VRAM,
                };
                bytes[..size_of::<DrmAmdgpuGemWaitIdleOut>()].copy_from_slice(out.as_bytes());
                Ok(())
            }
            DRM_IOCTL_AMDGPU_GEM_METADATA => {
                let mut meta = DrmAmdgpuGemMetadata::read_from_bytes(bytes).unwrap();
                assert_eq!(meta.handle, 500);
                assert_eq!(meta.op, AMDGPU_GEM_METADATA_OP_GET_METADATA);
                meta.data.flags = 0x1234_5678;
                meta.data.tiling_info = 0xabcd_ef01;
                bytes.copy_from_slice(meta.as_bytes());
                Ok(())
            }
            other => panic!("unexpected ioctl {other:#x}"),
        }
    }
}

impl Node for FakeNode {
    fn map(&self, _: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
    fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }
    fn handle_to_fd(&self, _: u32) -> Result<OwnedFd, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
    fn fd_to_handle(&self, _: BorrowedFd<'_>) -> Result<u32, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

struct NoVms;

impl VmMap for NoVms {
    type Mappings = Vec<Mapping<u32>>;
    fn get(&mut self, _: SessionVm) -> Option<&mut Vm<Self::Mappings>> {
        None
    }
    fn reserve(&mut self) -> Result<(), OutOfMemory> {
        Ok(())
    }
    fn insert(&mut self, _: SessionVm, _: Completion) -> Result<(), OutOfMemory> {
        Ok(())
    }
    fn remove(&mut self, _: SessionVm) {}
}

struct StubFile {
    guest_handle: u32,
    session_object: ObjectId,
}

impl GuestFile for StubFile {
    type Vms = NoVms;
    type Pinned = ();

    fn vms<R>(&mut self, f: impl FnOnce(&mut Self::Vms) -> R) -> R {
        f(&mut NoVms)
    }
    fn serialize(&mut self) -> Result<(), Errno> {
        Ok(())
    }
    fn object(&mut self, handle: u32) -> Result<ObjectId, Errno> {
        (handle == self.guest_handle)
            .then_some(self.session_object)
            .ok_or(Errno::ENOENT)
    }
    fn held(&mut self, _: ObjectId) -> Option<Object<Self>> {
        None
    }
    fn allocate<B: Buffer>(&mut self, _: NewObject, _: &mut B) -> Result<(), Errno> {
        unreachable!()
    }
    fn created(&mut self, _: ObjectId) {
        unreachable!()
    }
    fn caller_memory<B: Buffer>(
        &mut self,
        _: CallerMemory,
        _: &mut B,
    ) -> Result<CallerObject<()>, Errno> {
        unreachable!()
    }
    fn memory_created(&mut self, (): (), _: SessionId, _: ObjectId) -> Result<(), Errno> {
        unreachable!()
    }
    fn caller_object(&mut self, _: CallerMemory) -> Option<MemoryObject> {
        unreachable!()
    }
    fn driver_state(&mut self) -> DriverState {
        DriverState::default()
    }
    fn set_driver_state(&mut self, _: DriverState) {}
    fn handle(&mut self) -> Result<u32, Errno> {
        unreachable!()
    }
    fn object_fact(&mut self, _: FactObject, _: ObjectFact) -> Result<u64, Errno> {
        unreachable!()
    }
    fn device_fact(&mut self, _: DeviceFact) -> Result<u32, Errno> {
        unreachable!("a wait names no fact of the device")
    }
    fn character_file(&mut self, _: u32) -> Result<Option<SessionId>, Errno> {
        unreachable!("a wait names no character file")
    }
    fn queue(&mut self, _: QueueId) -> Result<Queue, Errno> {
        Err(Errno::ENOENT)
    }
    fn queue_banned(&mut self, _: QueueId) -> Result<bool, Errno> {
        unreachable!()
    }
    fn ban_queue(&mut self, _: QueueId) {
        unreachable!()
    }
    fn reserve_queue(&mut self) -> Result<(), Errno> {
        unreachable!()
    }
    fn add_queue(&mut self, _: QueueId, _: Queue) -> Result<(), Errno> {
        unreachable!()
    }
    fn add_bind_queue(&mut self, _: QueueId) -> Result<(), Errno> {
        unreachable!()
    }
    fn idle(&mut self, _: QueueId) -> Result<(), Errno> {
        unreachable!()
    }
    fn wait_fence(&mut self, _: Fence) -> Result<(), Errno> {
        unreachable!()
    }
    fn remove_queue(&mut self, _: QueueId) {
        unreachable!()
    }
    fn host_fence(&mut self, _: u32, _: Option<u64>) -> Result<Option<Fence>, Errno> {
        unreachable!()
    }
    fn wait(&mut self, _: u32, _: Option<u64>) -> Result<(), Errno> {
        unreachable!()
    }
    fn signal(&mut self, _: u32, _: Option<u64>) -> Result<(), Errno> {
        unreachable!()
    }
    fn reserve_proxy(&mut self) -> Result<(), Errno> {
        unreachable!()
    }
    fn signal_all(&mut self, _: Submitted) -> Result<(), Errno> {
        unreachable!()
    }
}

struct NoMemory;

impl UserMemory for NoMemory {
    fn read(&mut self, _: u64, _: &mut [u8]) -> Result<(), Fault> {
        Err(Fault)
    }
    fn write(&mut self, _: u64, _: &[u8]) -> Result<(), Fault> {
        Err(Fault)
    }
    fn accessible(&self, _: u64, _: usize) -> Result<(), Fault> {
        Err(Fault)
    }
}

struct FakeFacts {
    guest_monotonic_ns: u64,
}

impl Facts for FakeFacts {
    fn page_size(&self) -> NonZeroU64 {
        page_size()
    }
    fn ram(&self) -> u64 {
        1 << 30
    }
    fn ram_used(&self) -> u64 {
        0
    }
    fn clock(&mut self, clock: ClockId) -> Result<u64, Errno> {
        assert_eq!(clock, ClockId::Monotonic);
        Ok(self.guest_monotonic_ns)
    }
}

fn host_monotonic_ns() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(ts.tv_sec).unwrap() * 1_000_000_000 + u64::try_from(ts.tv_nsec).unwrap()
}

fn setup_session() -> (
    Arc<FakeNode>,
    LocalSession<Vendor>,
    mpsc::Receiver<SessionEvent>,
    ObjectId,
) {
    let vendor = Vendor::from_drm_name(DRIVER_NAME.as_bytes()).unwrap();
    let node = FakeNode::new();
    let (tx, rx) = mpsc::channel();
    let node_file = NodeFile {
        node: node.clone(),
        file: Arc::new(File::open("/dev/null").unwrap()),
    };
    let mut session = LocalSession::new(
        SessionId(1),
        vendor,
        node_file,
        Arc::new(move |event| tx.send(event).unwrap()),
        None,
        page_size(),
        SessionTables::default(),
    )
    .unwrap();
    let mut create = DrmAmdgpuGemCreate::default();
    let input: &mut DrmAmdgpuGemCreateIn = zerocopy::transmute_mut!(&mut create);
    *input = DrmAmdgpuGemCreateIn {
        bo_size: 4096,
        alignment: 4096,
        domains: u64::from(AMDGPU_GEM_DOMAIN_VRAM),
        domain_flags: 0,
    };
    let executed = session
        .call(nr::GEM_CREATE, create.as_bytes(), &[])
        .unwrap();
    let out = DrmAmdgpuGemCreateOut::read_from_prefix(&executed.called.args)
        .unwrap()
        .0;
    (node, session, rx, ObjectId::new(out.handle).unwrap())
}

fn roundtrip_ioctl(
    session: &mut LocalSession<Vendor>,
    file: &mut StubFile,
    facts: &mut FakeFacts,
    ioctl_nr: u32,
    caller_args: &mut [u8],
) -> Vec<u8> {
    let mut sent = caller_args.to_vec();
    let mut segments = Vec::new();
    let mut memory = NoMemory;
    let mut no_mem = |_: &mut StubFile, _| Err(Errno::EINVAL);
    let mut marshaller = Marshal::new(
        &mut memory,
        &mut segments,
        file,
        facts,
        Pass::Sent(&mut no_mem),
    );
    Amdgpu
        .ioctl::<Marshal<'_, '_, NoMemory, Vec<u8>, StubFile>>(ioctl_nr)
        .unwrap()
        .walk(&mut sent, &mut marshaller)
        .unwrap();

    let executed = session.call(ioctl_nr, &sent, &segments).unwrap();
    let mut returned_seg = executed.called.result.unwrap();
    let mut returned_args = executed.called.args.clone();
    let mut unmarshaller = Unmarshal::new(
        &mut memory,
        file,
        page_size(),
        &sent,
        &mut returned_args,
        Some(Segments::new(&mut returned_seg)),
        &mut segments,
    );
    Amdgpu
        .ioctl::<Unmarshal<'_, NoMemory, StubFile>>(ioctl_nr)
        .unwrap()
        .walk(caller_args, &mut unmarshaller)
        .unwrap();
    executed.called.args
}

#[test]
fn deadline_translation_handles_poll_infinite_expired_and_future_and_restores_caller_args() {
    let (node, mut session, _rx, object_id) = setup_session();
    let mut file = StubFile {
        guest_handle: 1,
        session_object: object_id,
    };
    let guest_now = 50_000_000_000u64;
    let mut facts = FakeFacts {
        guest_monotonic_ns: guest_now,
    };
    let delta = 2_000_000_000u64;
    let cases = [0u64, u64::MAX, guest_now - 5_000, guest_now + delta];

    let host_before = host_monotonic_ns();
    let mut wire_returned = Vec::new();
    for &timeout in &cases {
        let mut args = DrmAmdgpuGemWaitIdle::default();
        let input: &mut DrmAmdgpuGemWaitIdleIn = zerocopy::transmute_mut!(&mut args);
        *input = DrmAmdgpuGemWaitIdleIn {
            handle: 1,
            flags: 0,
            timeout,
        };
        let wire_args = roundtrip_ioctl(
            &mut session,
            &mut file,
            &mut facts,
            nr::GEM_WAIT_IDLE,
            args.as_mut_bytes(),
        );
        wire_returned.push(wire_args);
        let out: &DrmAmdgpuGemWaitIdleOut = zerocopy::transmute_ref!(&args.bindgen_union_field[0]);
        assert_eq!((out.status, out.domain), (0, AMDGPU_GEM_DOMAIN_VRAM));
        let restored: &DrmAmdgpuGemWaitIdleIn = zerocopy::transmute_ref!(&args);
        assert_eq!(restored.timeout, timeout);
    }
    let host_after = host_monotonic_ns();

    let seen = node.seen_timeouts.lock().unwrap();
    assert_eq!(seen[0], 0);
    assert_eq!(seen[1], u64::MAX);
    assert_eq!(seen[2], 0);
    assert!(seen[3] >= host_before + delta);
    assert!(seen[3] <= host_after + delta);

    // Wire returned args carry the relative duration, never host uptime.
    let wire_future = DrmAmdgpuGemWaitIdleIn::read_from_bytes(&wire_returned[3]).unwrap();
    assert_eq!(wire_future.timeout, delta);
}

#[test]
fn get_metadata_preserves_kernel_returned_data_flags_through_marshal_and_unmarshal() {
    let (_node, mut session, _rx, object_id) = setup_session();
    let mut file = StubFile {
        guest_handle: 1,
        session_object: object_id,
    };
    let mut facts = FakeFacts {
        guest_monotonic_ns: 1_000_000,
    };
    let mut meta = DrmAmdgpuGemMetadata::new_zeroed();
    meta.handle = 1;
    meta.op = AMDGPU_GEM_METADATA_OP_GET_METADATA;
    meta.data.flags = 0;

    drop(roundtrip_ioctl(
        &mut session,
        &mut file,
        &mut facts,
        nr::GEM_METADATA,
        meta.as_mut_bytes(),
    ));
    assert_eq!(meta.handle, 1);
    assert_eq!(meta.data.flags, 0x1234_5678);
    assert_eq!(meta.data.tiling_info, 0xabcd_ef01);
}

struct NoBackend;

impl Backend for NoBackend {
    fn session(&mut self) -> Result<SessionId, Errno> {
        unreachable!("unknown ctx_id should fail in Marshal::queue before reaching backend")
    }

    fn call(&mut self, _: &Request<&[u8]>, _: usize, _: Wait) -> Result<Reply<&mut [u8]>, Errno> {
        unreachable!("unknown ctx_id should fail in Marshal::queue before reaching backend")
    }

    fn wake(&mut self) {
        unreachable!()
    }
}

impl Waits for NoBackend {
    fn opened(&mut self) -> Result<Option<SessionId>, Errno> {
        unreachable!()
    }

    fn woken(&mut self) -> u64 {
        unreachable!()
    }

    fn sleep(&mut self, _: u64, _: u64) -> Slept {
        unreachable!()
    }

    fn ticks(&mut self, _: i64, _: bool) -> u64 {
        unreachable!()
    }

    fn mapped(&mut self, _: u64) -> Option<(SessionObject, u64)> {
        unreachable!()
    }

    fn watch(&mut self, _: Target) -> Result<WatchId, Errno> {
        unreachable!()
    }

    fn state(&mut self, _: SessionId, _: WatchId) -> Option<WatchState> {
        unreachable!()
    }

    fn cancel(&mut self, _: SessionId, _: WatchId) {
        unreachable!()
    }
}

#[test]
fn guest_forward_amdgpu_cs_unknown_ctx_returns_einval() {
    let mut file = StubFile {
        guest_handle: 1,
        session_object: ObjectId::new(1).unwrap(),
    };
    let mut facts = FakeFacts {
        guest_monotonic_ns: 1_000_000,
    };
    let mut memory = NoMemory;
    let mut backend = NoBackend;

    for ctx_id in [0, 999] {
        let mut cs = DrmAmdgpuCs::default();
        let input: &mut DrmAmdgpuCsIn = zerocopy::transmute_mut!(&mut cs);
        *input = DrmAmdgpuCsIn {
            ctx_id,
            bo_list_handle: 0,
            num_chunks: 0,
            flags: 0,
            chunks: 0,
        };
        assert_eq!(
            forward::<_, _, _, _, Vec<u8>>(
                &Amdgpu,
                &mut backend,
                &mut file,
                &mut memory,
                &mut facts,
                nr::CS,
                cs.as_mut_bytes(),
            ),
            Err(Errno::EINVAL),
            "ctx_id {ctx_id}"
        );
    }
}
