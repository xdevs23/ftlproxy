// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::fs::File;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::slice;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ftlproxy_amdgpu::nr as amdgpu_nr;
use ftlproxy_exec_local::{LocalSession, NodeFile, SessionTables};
use ftlproxy_executor::{CallError, CallOutcome, CancelFlag, Session, discard_events};
use ftlproxy_host_driver::{DeviceFile, Mapped, Node, page_size};
use ftlproxy_uapi::{ioc_nr, ioc_size};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_BO_LIST_OP_CREATE, AMDGPU_BO_LIST_OP_DESTROY, AMDGPU_BO_LIST_OP_UPDATE,
    AMDGPU_CTX_OP_ALLOC_CTX, AMDGPU_CTX_OP_GET_STABLE_PSTATE, AMDGPU_CTX_OP_QUERY_STATE,
    AMDGPU_CTX_OP_QUERY_STATE2, AMDGPU_CTX_OP_SET_STABLE_PSTATE, AMDGPU_CTX_STABLE_PSTATE_PEAK,
    AMDGPU_GEM_DOMAIN_GTT, AMDGPU_GEM_DOMAIN_VRAM, AMDGPU_GEM_METADATA_OP_GET_METADATA,
    AMDGPU_GEM_METADATA_OP_SET_METADATA, AMDGPU_GEM_OP_GET_GEM_CREATE_INFO,
    AMDGPU_GEM_OP_SET_PLACEMENT, AMDGPU_HW_IP_GFX, AMDGPU_INFO_ACCEL_WORKING,
    AMDGPU_VM_OP_RESERVE_VMID, AMDGPU_VM_OP_UNRESERVE_VMID, DRM_IOCTL_AMDGPU_BO_LIST,
    DRM_IOCTL_AMDGPU_CTX, DRM_IOCTL_AMDGPU_GEM_CREATE, DRM_IOCTL_AMDGPU_GEM_METADATA,
    DRM_IOCTL_AMDGPU_GEM_OP, DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE, DRM_IOCTL_AMDGPU_INFO,
    DRM_IOCTL_AMDGPU_VM, DRM_IOCTL_AMDGPU_WAIT_CS, DRM_IOCTL_AMDGPU_WAIT_FENCES, DrmAmdgpuBoList,
    DrmAmdgpuBoListEntry, DrmAmdgpuBoListIn, DrmAmdgpuBoListOut, DrmAmdgpuCtx, DrmAmdgpuCtxIn,
    DrmAmdgpuCtxOutBindgenTy1, DrmAmdgpuFence, DrmAmdgpuGemCreate, DrmAmdgpuGemCreateIn,
    DrmAmdgpuGemCreateOut, DrmAmdgpuGemMetadata, DrmAmdgpuGemOp, DrmAmdgpuGemWaitIdle,
    DrmAmdgpuGemWaitIdleIn, DrmAmdgpuGemWaitIdleOut, DrmAmdgpuInfo, DrmAmdgpuVm, DrmAmdgpuVmIn,
    DrmAmdgpuWaitCs, DrmAmdgpuWaitCsIn, DrmAmdgpuWaitFences, DrmAmdgpuWaitFencesIn,
};
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_DEVICE_QUERY, DRM_IOCTL_XE_EXEC, DRM_IOCTL_XE_EXEC_QUEUE_CREATE,
    DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY, DRM_IOCTL_XE_GEM_CREATE, DRM_IOCTL_XE_MADVISE,
    DRM_IOCTL_XE_VM_CREATE, DRM_XE_DEVICE_QUERY_CONFIG, DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
    DRM_XE_MEM_RANGE_ATTR_PAT, DRM_XE_VM_CREATE_FLAG_LR_MODE, DrmXeDeviceQuery,
    DrmXeEngineClassInstance, DrmXeExec, DrmXeExecQueueCreate, DrmXeExecQueueGetProperty,
    DrmXeGemCreate, DrmXeMadvise, DrmXeVmCreate,
};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::{Errno, SessionId};
use ftlproxy_xe::nr as xe_nr;
use zerocopy::{FromBytes, FromZeros, IntoBytes};

struct RecordingNode {
    issued: Mutex<Vec<u32>>,
    interrupted: Mutex<Vec<RawPthread>>,
    observed_timeouts: Mutex<Vec<u64>>,
    cancel_on_ioctl: Mutex<Option<CancelFlag>>,
    next_handle: AtomicU32,
}

impl RecordingNode {
    fn new() -> Arc<RecordingNode> {
        Arc::new(RecordingNode {
            issued: Mutex::new(Vec::new()),
            interrupted: Mutex::new(Vec::new()),
            observed_timeouts: Mutex::new(Vec::new()),
            cancel_on_ioctl: Mutex::new(None),
            next_handle: AtomicU32::new(100),
        })
    }

    fn issued(&self) -> Vec<u32> {
        self.issued.lock().unwrap().clone()
    }

    fn take_issued(&self) -> Vec<u32> {
        std::mem::take(&mut *self.issued.lock().unwrap())
    }

    fn take_timeouts(&self) -> Vec<u64> {
        std::mem::take(&mut *self.observed_timeouts.lock().unwrap())
    }

    fn cancel_during_next_ioctl(&self, cancel: CancelFlag) {
        *self.cancel_on_ioctl.lock().unwrap() = Some(cancel);
    }

    fn interrupted(&self) -> Vec<RawPthread> {
        self.interrupted.lock().unwrap().clone()
    }
}

impl DeviceFile for RecordingNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        self.issued.lock().unwrap().push(cmd);
        // SAFETY: `LocalSession` passes argument buffers sized by `ioc_size(cmd)`.
        let bytes = unsafe { slice::from_raw_parts_mut(arg.cast::<u8>(), ioc_size(cmd)) };
        match cmd {
            DRM_IOCTL_XE_GEM_CREATE => {
                let create = DrmXeGemCreate::mut_from_bytes(bytes).unwrap();
                create.handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
            }
            DRM_IOCTL_XE_VM_CREATE => {
                let create = DrmXeVmCreate::mut_from_bytes(bytes).unwrap();
                create.vm_id = self.next_handle.fetch_add(1, Ordering::Relaxed);
            }
            DRM_IOCTL_XE_EXEC_QUEUE_CREATE => {
                let create = DrmXeExecQueueCreate::mut_from_bytes(bytes).unwrap();
                create.exec_queue_id = self.next_handle.fetch_add(1, Ordering::Relaxed);
            }
            DRM_IOCTL_XE_DEVICE_QUERY => {
                let query = DrmXeDeviceQuery::mut_from_bytes(bytes).unwrap();
                if query.size == 0 {
                    query.size = 16;
                } else {
                    assert_eq!(query.size, 16);
                    let ptr = usize::try_from(query.data).unwrap() as *mut u8;
                    // SAFETY: `LocalSession` allocated a 16-byte output buffer at `query.data`.
                    let out = unsafe { slice::from_raw_parts_mut(ptr, 16) };
                    out.fill(0x5a);
                }
            }
            DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY => {
                let prop = DrmXeExecQueueGetProperty::mut_from_bytes(bytes).unwrap();
                prop.value = 0;
            }
            DRM_IOCTL_AMDGPU_GEM_CREATE => {
                let out = DrmAmdgpuGemCreateOut {
                    handle: self.next_handle.fetch_add(1, Ordering::Relaxed),
                    pad: 0,
                };
                bytes[..size_of::<DrmAmdgpuGemCreateOut>()].copy_from_slice(out.as_bytes());
            }
            DRM_IOCTL_AMDGPU_CTX => {
                let input = DrmAmdgpuCtxIn::read_from_bytes(bytes).unwrap();
                if input.op == AMDGPU_CTX_OP_ALLOC_CTX {
                    let out = DrmAmdgpuCtxOutBindgenTy1 {
                        ctx_id: self.next_handle.fetch_add(1, Ordering::Relaxed),
                        pad: 0,
                    };
                    bytes[..size_of::<DrmAmdgpuCtxOutBindgenTy1>()].copy_from_slice(out.as_bytes());
                }
            }
            DRM_IOCTL_AMDGPU_INFO => {
                let info = DrmAmdgpuInfo::read_from_bytes(bytes).unwrap();
                let ptr = usize::try_from(info.return_pointer).unwrap() as *mut u8;
                // SAFETY: `LocalSession` allocated `return_size` bytes at `return_pointer`.
                let out = unsafe { slice::from_raw_parts_mut(ptr, info.return_size as usize) };
                out.fill(1);
            }
            DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE => {
                let input = DrmAmdgpuGemWaitIdleIn::read_from_prefix(bytes).unwrap().0;
                self.observed_timeouts.lock().unwrap().push(input.timeout);
                let out = DrmAmdgpuGemWaitIdleOut {
                    status: 0,
                    domain: AMDGPU_GEM_DOMAIN_VRAM,
                };
                bytes[..size_of::<DrmAmdgpuGemWaitIdleOut>()].copy_from_slice(out.as_bytes());
            }
            DRM_IOCTL_AMDGPU_BO_LIST => {
                let input = DrmAmdgpuBoListIn::read_from_bytes(bytes).unwrap();
                if input.operation == AMDGPU_BO_LIST_OP_CREATE {
                    let out = DrmAmdgpuBoListOut {
                        list_handle: 7,
                        pad: 0,
                    };
                    bytes[..size_of::<DrmAmdgpuBoListOut>()].copy_from_slice(out.as_bytes());
                }
            }
            DRM_IOCTL_AMDGPU_WAIT_CS => {
                let input = DrmAmdgpuWaitCsIn::read_from_prefix(bytes).unwrap().0;
                self.observed_timeouts.lock().unwrap().push(input.timeout);
            }
            DRM_IOCTL_XE_EXEC
            | DRM_IOCTL_XE_MADVISE
            | DRM_IOCTL_AMDGPU_VM
            | DRM_IOCTL_AMDGPU_GEM_METADATA
            | DRM_IOCTL_AMDGPU_GEM_OP
            | DRM_IOCTL_AMDGPU_WAIT_FENCES => {}
            other => panic!("unexpected ioctl {other:#x}"),
        }
        if let Some(cancel) = self.cancel_on_ioctl.lock().unwrap().take() {
            cancel.cancel();
        }
        Ok(())
    }
}

impl Node for RecordingNode {
    fn map(&self, _: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn interrupt(&self, thread: RawPthread) -> Result<(), Errno> {
        self.interrupted.lock().unwrap().push(thread);
        Ok(())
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

fn session_for(driver: &str) -> (Arc<RecordingNode>, LocalSession<Vendor>) {
    let vendor = Vendor::from_drm_name(driver.as_bytes()).unwrap();
    let node = RecordingNode::new();
    let file = Arc::new(File::open("/dev/null").unwrap());
    let session = LocalSession::new(
        SessionId(1),
        vendor,
        NodeFile {
            node: node.clone(),
            file,
        },
        discard_events(),
        None,
        page_size(),
        SessionTables::default(),
    )
    .unwrap();
    (node, session)
}

fn no_extensions() -> Vec<u8> {
    let mut segments = Vec::new();
    segment::append(&mut segments, &[]).unwrap();
    segments
}

fn setup_amdgpu_resources(session: &mut LocalSession<Vendor>) -> (u32, u32) {
    let mut gem_create = DrmAmdgpuGemCreate::new_zeroed();
    let gem_in: &mut DrmAmdgpuGemCreateIn = zerocopy::transmute_mut!(&mut gem_create);
    gem_in.bo_size = 4096;
    gem_in.domains = u64::from(AMDGPU_GEM_DOMAIN_VRAM);
    let CallOutcome::Ready(created_bo) = session
        .call_deferred(amdgpu_nr::GEM_CREATE, gem_create.as_bytes(), &[])
        .unwrap()
    else {
        panic!("AMDGPU_GEM_CREATE must stay CallOutcome::Ready");
    };
    let bo_handle = DrmAmdgpuGemCreateOut::read_from_prefix(&created_bo.called.args)
        .unwrap()
        .0
        .handle;

    let mut ctx_alloc = DrmAmdgpuCtx::new_zeroed();
    let alloc_in: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut ctx_alloc);
    alloc_in.op = AMDGPU_CTX_OP_ALLOC_CTX;
    let CallOutcome::Ready(created_ctx) = session
        .call_deferred(amdgpu_nr::CTX, ctx_alloc.as_bytes(), &[])
        .unwrap()
    else {
        panic!("AMDGPU_CTX(ALLOC_CTX) must stay CallOutcome::Ready");
    };
    let ctx_id = DrmAmdgpuCtxOutBindgenTy1::read_from_prefix(&created_ctx.called.args)
        .unwrap()
        .0
        .ctx_id;
    (bo_handle, ctx_id)
}

#[test]
fn xe_device_query_returns_concurrent_without_issuing_on_session_thread() {
    let (node, mut session) = session_for(ftlproxy_xe::DRIVER_NAME);

    let ask = DrmXeDeviceQuery {
        query: DRM_XE_DEVICE_QUERY_CONFIG,
        ..Default::default()
    };
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(xe_nr::DEVICE_QUERY, ask.as_bytes(), &[])
        .unwrap()
    else {
        panic!("XE_DEVICE_QUERY(size=0) must return CallOutcome::Concurrent");
    };
    assert_eq!(node.issued(), [] as [u32; 0]);
    let executed = pending.run(&CancelFlag::new()).unwrap();
    assert_eq!(node.take_issued(), [DRM_IOCTL_XE_DEVICE_QUERY]);
    let returned = DrmXeDeviceQuery::read_from_bytes(&executed.called.args).unwrap();
    assert_eq!(returned.size, 16);

    let fetch = DrmXeDeviceQuery {
        query: DRM_XE_DEVICE_QUERY_CONFIG,
        size: 16,
        ..Default::default()
    };
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(xe_nr::DEVICE_QUERY, fetch.as_bytes(), &[])
        .unwrap()
    else {
        panic!("XE_DEVICE_QUERY(size=16) must return CallOutcome::Concurrent");
    };
    assert_eq!(node.issued(), [] as [u32; 0]);
    let executed = pending.run(&CancelFlag::new()).unwrap();
    assert_eq!(
        node.take_issued(),
        [DRM_IOCTL_XE_DEVICE_QUERY, DRM_IOCTL_XE_DEVICE_QUERY]
    );
    let mut segs = executed.called.result.unwrap();
    let payload = Segments::new(&mut segs).next().unwrap().unwrap();
    assert_eq!(payload, &[0x5a; 16]);
}

fn setup_xe_resources(session: &mut LocalSession<Vendor>) -> (u32, u32) {
    let gem = DrmXeGemCreate {
        size: 4096,
        placement: 1,
        cpu_caching: 1,
        ..Default::default()
    };
    let CallOutcome::Ready(created_gem) = session
        .call_deferred(xe_nr::GEM_CREATE, gem.as_bytes(), &no_extensions())
        .unwrap()
    else {
        panic!("XE_GEM_CREATE must stay CallOutcome::Ready");
    };
    assert!(created_gem.called.result.is_ok());

    let vm_create = DrmXeVmCreate {
        flags: DRM_XE_VM_CREATE_FLAG_LR_MODE,
        ..Default::default()
    };
    let CallOutcome::Ready(created_vm) = session
        .call_deferred(xe_nr::VM_CREATE, vm_create.as_bytes(), &[])
        .unwrap()
    else {
        panic!("XE_VM_CREATE must stay CallOutcome::Ready");
    };
    let vm_id = DrmXeVmCreate::read_from_bytes(&created_vm.called.args)
        .unwrap()
        .vm_id;

    let queue_create = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id,
        ..Default::default()
    };
    let mut queue_segs = no_extensions();
    segment::append(
        &mut queue_segs,
        DrmXeEngineClassInstance::default().as_bytes(),
    )
    .unwrap();
    let CallOutcome::Ready(created_queue) = session
        .call_deferred(
            xe_nr::EXEC_QUEUE_CREATE,
            queue_create.as_bytes(),
            &queue_segs,
        )
        .unwrap()
    else {
        panic!("XE_EXEC_QUEUE_CREATE must stay CallOutcome::Ready");
    };
    let queue_id = DrmXeExecQueueCreate::read_from_bytes(&created_queue.called.args)
        .unwrap()
        .exec_queue_id;
    (vm_id, queue_id)
}

#[test]
fn xe_mutating_calls_stay_ready_and_queue_property_is_concurrent() {
    let (node, mut session) = session_for(ftlproxy_xe::DRIVER_NAME);
    let (vm_id, queue_id) = setup_xe_resources(&mut session);

    let exec = DrmXeExec {
        exec_queue_id: queue_id,
        num_batch_buffer: 1,
        address: 0x10_0000,
        ..Default::default()
    };
    let CallOutcome::Ready(executed) = session
        .call_deferred(xe_nr::EXEC, exec.as_bytes(), &[])
        .unwrap()
    else {
        panic!("XE_EXEC must stay CallOutcome::Ready");
    };
    assert!(executed.called.result.is_ok());

    let madvise = DrmXeMadvise {
        start: 0x10_0000,
        range: 4096,
        vm_id,
        type_: DRM_XE_MEM_RANGE_ATTR_PAT,
        ..Default::default()
    };
    let CallOutcome::Ready(advised) = session
        .call_deferred(ioc_nr(DRM_IOCTL_XE_MADVISE), madvise.as_bytes(), &[])
        .unwrap()
    else {
        panic!("XE_MADVISE must stay CallOutcome::Ready");
    };
    assert!(advised.called.result.is_ok());

    assert_eq!(
        node.take_issued(),
        [
            DRM_IOCTL_XE_GEM_CREATE,
            DRM_IOCTL_XE_VM_CREATE,
            DRM_IOCTL_XE_EXEC_QUEUE_CREATE,
            DRM_IOCTL_XE_EXEC,
            DRM_IOCTL_XE_MADVISE,
        ]
    );
    let prop = DrmXeExecQueueGetProperty {
        exec_queue_id: queue_id,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        ..Default::default()
    };
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(xe_nr::EXEC_QUEUE_GET_PROPERTY, prop.as_bytes(), &[])
        .unwrap()
    else {
        panic!("XE_EXEC_QUEUE_GET_PROPERTY must return CallOutcome::Concurrent");
    };
    assert_eq!(node.issued(), [] as [u32; 0]);
    let executed = pending.run(&CancelFlag::new()).unwrap();
    assert_eq!(node.take_issued(), [DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY]);
    let returned = DrmXeExecQueueGetProperty::read_from_bytes(&executed.called.args).unwrap();
    assert_eq!(
        returned.exec_queue_id, queue_id,
        "guest queue id must be restored"
    );
}

#[test]
fn amdgpu_read_only_and_wait_calls_return_concurrent() {
    let (node, mut session) = session_for(ftlproxy_amdgpu::DRIVER_NAME);
    let (bo_handle, ctx_id) = setup_amdgpu_resources(&mut session);
    assert_eq!(
        node.take_issued(),
        [DRM_IOCTL_AMDGPU_GEM_CREATE, DRM_IOCTL_AMDGPU_CTX]
    );

    let mut info = DrmAmdgpuInfo::new_zeroed();
    info.query = AMDGPU_INFO_ACCEL_WORKING;
    info.return_size = 4;
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(amdgpu_nr::INFO, info.as_bytes(), &[])
        .unwrap()
    else {
        panic!("AMDGPU_INFO must return CallOutcome::Concurrent");
    };
    assert_eq!(node.issued(), [] as [u32; 0]);
    let executed = pending.run(&CancelFlag::new()).unwrap();
    assert_eq!(node.take_issued(), [DRM_IOCTL_AMDGPU_INFO]);
    assert!(executed.called.result.is_ok());

    for op in [
        AMDGPU_CTX_OP_QUERY_STATE,
        AMDGPU_CTX_OP_QUERY_STATE2,
        AMDGPU_CTX_OP_GET_STABLE_PSTATE,
    ] {
        let mut ctx = DrmAmdgpuCtx::new_zeroed();
        let input: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut ctx);
        input.op = op;
        input.ctx_id = ctx_id;
        assert!(
            matches!(
                session
                    .call_deferred(amdgpu_nr::CTX, ctx.as_bytes(), &[])
                    .unwrap(),
                CallOutcome::Concurrent(_)
            ),
            "AMDGPU_CTX op {op} must return CallOutcome::Concurrent"
        );
    }

    let mut meta_get = DrmAmdgpuGemMetadata::new_zeroed();
    meta_get.handle = bo_handle;
    meta_get.op = AMDGPU_GEM_METADATA_OP_GET_METADATA;
    assert!(matches!(
        session
            .call_deferred(amdgpu_nr::GEM_METADATA, meta_get.as_bytes(), &[])
            .unwrap(),
        CallOutcome::Concurrent(_)
    ));

    let mut op_get = DrmAmdgpuGemOp::new_zeroed();
    op_get.handle = bo_handle;
    op_get.op = AMDGPU_GEM_OP_GET_GEM_CREATE_INFO;
    assert!(matches!(
        session
            .call_deferred(amdgpu_nr::GEM_OP, op_get.as_bytes(), &[])
            .unwrap(),
        CallOutcome::Concurrent(_)
    ));
}

#[test]
fn amdgpu_wait_ioctls_return_concurrent() {
    let (node, mut session) = session_for(ftlproxy_amdgpu::DRIVER_NAME);
    let (bo_handle, ctx_id) = setup_amdgpu_resources(&mut session);
    assert_eq!(
        node.take_issued(),
        [DRM_IOCTL_AMDGPU_GEM_CREATE, DRM_IOCTL_AMDGPU_CTX]
    );

    let mut wait_idle = DrmAmdgpuGemWaitIdle::new_zeroed();
    let wait_in: &mut DrmAmdgpuGemWaitIdleIn = zerocopy::transmute_mut!(&mut wait_idle);
    wait_in.handle = bo_handle;
    wait_in.timeout = 0;
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(amdgpu_nr::GEM_WAIT_IDLE, wait_idle.as_bytes(), &[])
        .unwrap()
    else {
        panic!("AMDGPU_GEM_WAIT_IDLE must return CallOutcome::Concurrent");
    };
    assert_eq!(node.issued(), [] as [u32; 0]);
    let executed = pending.run(&CancelFlag::new()).unwrap();
    assert_eq!(node.take_issued(), [DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE]);
    assert!(executed.called.result.is_ok());

    let mut wait_cs = DrmAmdgpuWaitCs::new_zeroed();
    let wait_cs_in: &mut DrmAmdgpuWaitCsIn = zerocopy::transmute_mut!(&mut wait_cs);
    wait_cs_in.ctx_id = ctx_id;
    wait_cs_in.ip_type = AMDGPU_HW_IP_GFX;
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(amdgpu_nr::WAIT_CS, wait_cs.as_bytes(), &[])
        .unwrap()
    else {
        panic!("AMDGPU_WAIT_CS must return CallOutcome::Concurrent");
    };
    assert!(
        pending
            .run(&CancelFlag::new())
            .unwrap()
            .called
            .result
            .is_ok()
    );

    let mut wait_fences = DrmAmdgpuWaitFences::new_zeroed();
    let wait_fences_in: &mut DrmAmdgpuWaitFencesIn = zerocopy::transmute_mut!(&mut wait_fences);
    wait_fences_in.fence_count = 1;
    let fence = DrmAmdgpuFence {
        ctx_id,
        ip_type: AMDGPU_HW_IP_GFX,
        ip_instance: 0,
        ring: 0,
        seq_no: 1,
    };
    let mut fence_segs = Vec::new();
    segment::append(&mut fence_segs, fence.as_bytes()).unwrap();
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(amdgpu_nr::WAIT_FENCES, wait_fences.as_bytes(), &fence_segs)
        .unwrap()
    else {
        panic!("AMDGPU_WAIT_FENCES must return CallOutcome::Concurrent");
    };
    assert!(
        pending
            .run(&CancelFlag::new())
            .unwrap()
            .called
            .result
            .is_ok()
    );
}

#[test]
fn amdgpu_mutating_calls_stay_ready() {
    let (_node, mut session) = session_for(ftlproxy_amdgpu::DRIVER_NAME);
    let (bo_handle, ctx_id) = setup_amdgpu_resources(&mut session);

    let entry = DrmAmdgpuBoListEntry {
        bo_handle,
        bo_priority: 0,
    };
    let mut entry_segs = Vec::new();
    segment::append(&mut entry_segs, entry.as_bytes()).unwrap();
    for (op, list_handle, segs, count, size) in [
        (AMDGPU_BO_LIST_OP_CREATE, 0, entry_segs.as_slice(), 1, 8),
        (AMDGPU_BO_LIST_OP_UPDATE, 7, entry_segs.as_slice(), 1, 8),
        (AMDGPU_BO_LIST_OP_DESTROY, 7, &[][..], 0, 0),
    ] {
        let mut bo_list = DrmAmdgpuBoList::new_zeroed();
        let input: &mut DrmAmdgpuBoListIn = zerocopy::transmute_mut!(&mut bo_list);
        input.operation = op;
        input.list_handle = list_handle;
        input.bo_number = count;
        input.bo_info_size = size;
        assert!(
            matches!(
                session
                    .call_deferred(amdgpu_nr::BO_LIST, bo_list.as_bytes(), segs)
                    .unwrap(),
                CallOutcome::Ready(_)
            ),
            "AMDGPU_BO_LIST op {op} must stay CallOutcome::Ready"
        );
    }

    for op in [AMDGPU_VM_OP_RESERVE_VMID, AMDGPU_VM_OP_UNRESERVE_VMID] {
        let mut vm = DrmAmdgpuVm::new_zeroed();
        let input: &mut DrmAmdgpuVmIn = zerocopy::transmute_mut!(&mut vm);
        input.op = op;
        assert!(
            matches!(
                session
                    .call_deferred(amdgpu_nr::VM, vm.as_bytes(), &[])
                    .unwrap(),
                CallOutcome::Ready(_)
            ),
            "AMDGPU_VM op {op} must stay CallOutcome::Ready"
        );
    }

    let mut meta_set = DrmAmdgpuGemMetadata::new_zeroed();
    meta_set.handle = bo_handle;
    meta_set.op = AMDGPU_GEM_METADATA_OP_SET_METADATA;
    assert!(matches!(
        session
            .call_deferred(amdgpu_nr::GEM_METADATA, meta_set.as_bytes(), &[])
            .unwrap(),
        CallOutcome::Ready(_)
    ));

    let mut op_set = DrmAmdgpuGemOp::new_zeroed();
    op_set.handle = bo_handle;
    op_set.op = AMDGPU_GEM_OP_SET_PLACEMENT;
    op_set.value = u64::from(AMDGPU_GEM_DOMAIN_GTT);
    assert!(matches!(
        session
            .call_deferred(amdgpu_nr::GEM_OP, op_set.as_bytes(), &[])
            .unwrap(),
        CallOutcome::Ready(_)
    ));

    let mut ctx_set = DrmAmdgpuCtx::new_zeroed();
    let input: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut ctx_set);
    input.op = AMDGPU_CTX_OP_SET_STABLE_PSTATE;
    input.flags = AMDGPU_CTX_STABLE_PSTATE_PEAK;
    input.ctx_id = ctx_id;
    assert!(matches!(
        session
            .call_deferred(amdgpu_nr::CTX, ctx_set.as_bytes(), &[])
            .unwrap(),
        CallOutcome::Ready(_)
    ));
}

#[test]
fn cancel_flag_aborts_pending_call_before_issue_and_interrupter_calls_node() {
    let (node, mut session) = session_for(ftlproxy_xe::DRIVER_NAME);

    let ask = DrmXeDeviceQuery {
        query: DRM_XE_DEVICE_QUERY_CONFIG,
        ..Default::default()
    };
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(xe_nr::DEVICE_QUERY, ask.as_bytes(), &[])
        .unwrap()
    else {
        panic!("expected CallOutcome::Concurrent");
    };
    pending.interrupter().unwrap()(42).unwrap();
    assert_eq!(node.interrupted(), [42]);

    let cancel = CancelFlag::new();
    cancel.cancel();
    assert!(matches!(
        pending.run(&cancel),
        Err(CallError::Refused(Errno::ECANCELED))
    ));
    assert_eq!(
        node.issued(),
        [] as [u32; 0],
        "cancelled PendingCall must not issue any ioctl"
    );

    let fetch = DrmXeDeviceQuery {
        query: DRM_XE_DEVICE_QUERY_CONFIG,
        size: 16,
        ..Default::default()
    };
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(xe_nr::DEVICE_QUERY, fetch.as_bytes(), &[])
        .unwrap()
    else {
        panic!("expected CallOutcome::Concurrent");
    };
    assert!(matches!(
        pending.run(&cancel),
        Err(CallError::Refused(Errno::ECANCELED))
    ));
    assert_eq!(
        node.issued(),
        [] as [u32; 0],
        "cancelled length-checked PendingCall must not issue any ioctl"
    );
}

#[test]
fn disarm_zeroes_deadline_timeout_before_ioctl_runs() {
    let (node, mut session) = session_for(ftlproxy_amdgpu::DRIVER_NAME);
    let (bo_handle, ctx_id) = setup_amdgpu_resources(&mut session);
    assert_eq!(
        node.take_issued(),
        [DRM_IOCTL_AMDGPU_GEM_CREATE, DRM_IOCTL_AMDGPU_CTX]
    );

    let mut wait_cs = DrmAmdgpuWaitCs::new_zeroed();
    let wait_cs_in: &mut DrmAmdgpuWaitCsIn = zerocopy::transmute_mut!(&mut wait_cs);
    wait_cs_in.ctx_id = ctx_id;
    wait_cs_in.ip_type = AMDGPU_HW_IP_GFX;
    wait_cs_in.timeout = 5_000_000_000;
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(amdgpu_nr::WAIT_CS, wait_cs.as_bytes(), &[])
        .unwrap()
    else {
        panic!("AMDGPU_WAIT_CS must return CallOutcome::Concurrent");
    };
    let disarm = pending
        .disarmer()
        .expect("AMDGPU_WAIT_CS must expose a deadline disarmer");
    disarm();
    assert!(
        pending
            .run(&CancelFlag::new())
            .unwrap()
            .called
            .result
            .is_ok()
    );
    assert_eq!(node.take_issued(), [DRM_IOCTL_AMDGPU_WAIT_CS]);
    assert_eq!(
        node.take_timeouts(),
        [0],
        "disarm() before ioctl must zero the rewritten deadline timeout"
    );

    let mut wait_idle = DrmAmdgpuGemWaitIdle::new_zeroed();
    let wait_in: &mut DrmAmdgpuGemWaitIdleIn = zerocopy::transmute_mut!(&mut wait_idle);
    wait_in.handle = bo_handle;
    wait_in.timeout = u64::MAX;
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(amdgpu_nr::GEM_WAIT_IDLE, wait_idle.as_bytes(), &[])
        .unwrap()
    else {
        panic!("AMDGPU_GEM_WAIT_IDLE must return CallOutcome::Concurrent");
    };
    let disarm = pending
        .disarmer()
        .expect("AMDGPU_GEM_WAIT_IDLE must expose a deadline disarmer");
    disarm();
    assert!(
        pending
            .run(&CancelFlag::new())
            .unwrap()
            .called
            .result
            .is_ok()
    );
    assert_eq!(node.take_issued(), [DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE]);
    assert_eq!(
        node.take_timeouts(),
        [0],
        "disarm() before ioctl must zero an infinite timeout"
    );

    // Mid-ioctl cancellation must return ECANCELED even if the ioctl itself returned Ok.
    let CallOutcome::Concurrent(pending) = session
        .call_deferred(amdgpu_nr::GEM_WAIT_IDLE, wait_idle.as_bytes(), &[])
        .unwrap()
    else {
        panic!("AMDGPU_GEM_WAIT_IDLE must return CallOutcome::Concurrent");
    };
    let cancel = CancelFlag::new();
    node.cancel_during_next_ioctl(cancel.clone());
    assert!(matches!(
        pending.run(&cancel),
        Err(CallError::Refused(Errno::ECANCELED))
    ));
    assert_eq!(node.take_issued(), [DRM_IOCTL_AMDGPU_GEM_WAIT_IDLE]);
    assert_eq!(node.take_timeouts(), [u64::MAX]);
}
