// SPDX-License-Identifier: GPL-3.0-only

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ftlproxy_backend_objects::{Failure, Guest, HoldTimes, Objects, SessionPeers, Shares};
use ftlproxy_backend_region::{Region, SessionIds};
use ftlproxy_backend_region_fake::{self as fake, Fake};
use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{Completion, Feature, Ioctl, Operation, Registry, Visitor};
use ftlproxy_executor::{CallError, InProcessSession};
use ftlproxy_log::LogFile;
use ftlproxy_residency_direct::Direct;
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::{ioc_nr, narrow};
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::pages::{self, PageRun};
use ftlproxy_wire::session::{Compare, Fence, ObjectId, Watch, WatchId};
use ftlproxy_wire::{Errno, SessionId, ShareId};
use ftlproxy_xe::nr::{EXEC, EXEC_QUEUE_CREATE, GEM_CREATE, VM_BIND, VM_CREATE};
use ftlproxy_xe_host::XeHost;
use tempfile::TempDir;
use vm_memory::{GuestAddress, GuestMemoryMmap};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::recording_session::{RecordedRequest, RecordingSession};
use super::{PAGE, RAM};
use crate::recorded_requests::RecordedRequests;
use crate::{HOST_PAGE, no_extensions, unshared, xe_vendor};

const GEM_CLOSE: u32 = ioc_nr(DRM_IOCTL_GEM_CLOSE);

struct NoHold;

impl Guest for NoHold {
    fn hold(&self) -> Result<(), Errno> {
        panic!("Direct holds the guest for no read-back")
    }

    fn resume(&self, _: HoldTimes) {
        panic!("Direct resumes no hold")
    }
}

#[derive(Clone, Copy)]
pub(super) struct Counting(&'static AtomicUsize);

impl Registry for Counting {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        let _earlier_walks_read_from_the_total = self.0.fetch_add(1, Ordering::Relaxed);
        xe_vendor().ioctl(nr)
    }

    fn file_vm(&self) -> Option<Completion> {
        xe_vendor().file_vm()
    }
}

impl FileRegistry for Counting {}

impl Policy for Counting {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        xe_vendor().check_use(used)
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        xe_vendor().host_rewrite(operation)
    }
}

pub(super) struct Setup {
    pub(super) objects: Objects<Counting, dyn InProcessSession>,
    pub(super) executor: Box<dyn InProcessSession>,
    pub(super) memory: GuestMemoryMmap,
    seen: RecordedRequests<RecordedRequest>,
    pub(super) walks: &'static AtomicUsize,
    pub(super) offset_error: Arc<Mutex<Option<Errno>>>,
    pub(super) region: Arc<Region>,
    pub(super) frontend: Arc<Fake>,
    _log: Arc<TempDir>,
}

/// What the sessions of one device have in common: guest RAM, the region and the log.
pub(super) struct Device {
    memory: GuestMemoryMmap,
    region: Arc<Region>,
    frontend: Arc<Fake>,
    log: Arc<TempDir>,
}

impl Device {
    pub(super) fn new() -> Device {
        let dir = tempfile::tempdir().unwrap();
        let log = LogFile::create(dir.path(), "test-direct")
            .unwrap()
            .log()
            .clone();
        let (region, frontend) = fake::region(16 * PAGE, HOST_PAGE, &log);
        let memory =
            GuestMemoryMmap::from_ranges(&[(GuestAddress(RAM), 16 * pages::PAGE_SIZE)]).unwrap();
        Device {
            memory,
            region,
            frontend,
            log: Arc::new(dir),
        }
    }

    /// A session of the device, numbered `id`, whose objects share through `shares`.
    pub(super) fn session(&self, id: SessionId, shares: Arc<Shares>) -> Setup {
        let ids = SessionIds {
            device: id,
            executor: id,
        };
        let release = |object| panic!("{object:?} was released");
        let session_region = self
            .region
            .session(0, ids, Box::new(fake::Running(release)));
        let offset_error = Arc::new(Mutex::new(None));
        let (executor, seen) = RecordingSession::new(offset_error.clone());
        let walks: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(0)));
        let residency = Arc::new(Direct::new(XeHost));
        Setup {
            objects: Objects::new(
                Counting(walks),
                residency.clone(),
                Some(residency),
                Some(session_region),
                Box::new(NoHold),
                SessionPeers {
                    shares,
                    listed: crate::listed_alone(),
                },
                Arc::default(),
            ),
            executor: Box::new(executor),
            memory: self.memory.clone(),
            seen,
            walks,
            offset_error,
            region: self.region.clone(),
            frontend: self.frontend.clone(),
            _log: self.log.clone(),
        }
    }
}

impl Setup {
    pub(super) fn new() -> Self {
        Device::new().session(SessionId(1), unshared())
    }

    pub(super) fn call<T: IntoBytes + FromBytes + Immutable>(
        &mut self,
        nr: u32,
        args: &T,
        segments: &[u8],
        runs: Option<&[PageRun]>,
    ) -> Result<(T, Option<Fence>), Failure> {
        let mut list = Vec::new();
        if let Some(runs) = runs {
            pages::push(&mut list, runs).unwrap();
        }
        let forwarded = self.objects.call(
            self.executor.as_mut(),
            &self.memory,
            ftlproxy_backend_objects::CallArgs {
                nr,
                args: args.as_bytes(),
                segments,
                pages: &mut list,
                max_return_segments: u32::MAX,
            },
            |_| Ok(()),
        )?;
        let executed = match forwarded {
            ftlproxy_backend_objects::Forwarded::Ready { executed, .. } => executed,
            ftlproxy_backend_objects::Forwarded::DeferredBind { executed, bind, .. } => {
                bind.wait().map_err(|_| Failure::Call(CallError::Lost))?;
                executed
            }
            ftlproxy_backend_objects::Forwarded::Concurrent { call, .. } => call
                .run(&ftlproxy_executor::CancelFlag::new())
                .map_err(Failure::Call)?,
        };
        let returned_segments = executed
            .called
            .result
            .map_err(|errno| Failure::Call(CallError::Refused(errno)))?;
        assert!(returned_segments.is_empty(), "the call returns no segments");
        Ok((
            T::read_from_bytes(&executed.called.args).unwrap(),
            executed.fence,
        ))
    }

    pub(super) fn create(&mut self, runs: &[PageRun]) -> u32 {
        let create = DrmXeGemCreate {
            size: runs.iter().map(|run| run.len).sum(),
            placement: 1,
            cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
            ..Default::default()
        };
        self.call(GEM_CREATE, &create, &no_extensions(), Some(runs))
            .unwrap()
            .0
            .handle
    }

    pub(super) fn create_host(&mut self) -> u32 {
        let create = DrmXeGemCreate {
            size: PAGE,
            placement: 2,
            cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WC) },
            ..Default::default()
        };
        self.call(GEM_CREATE, &create, &no_extensions(), None)
            .unwrap()
            .0
            .handle
    }

    pub(super) fn vm(&mut self) -> u32 {
        self.call(VM_CREATE, &DrmXeVmCreate::default(), &[], None)
            .unwrap()
            .0
            .vm_id
    }

    pub(super) fn bind(&mut self, vm: u32, operation: u32, object: u32, addr: u64, range: u64) {
        let operation = DrmXeVmBindOp {
            op: operation,
            ..Setup::map_operation(object, addr, range)
        };
        self.bind_operations(vm, &[operation]).unwrap();
    }

    pub(super) fn bind_operations(
        &mut self,
        vm: u32,
        operations: &[DrmXeVmBindOp],
    ) -> Result<(), Failure> {
        let mut bind = DrmXeVmBind {
            vm_id: vm,
            num_binds: u32::try_from(operations.len()).unwrap(),
            ..Default::default()
        };
        let mut segments = Vec::new();
        match operations {
            [] => {}
            [one] => {
                let inline: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut bind.anon_1);
                *inline = *one;
            }
            _ => ftlproxy_wire::segment::append(&mut segments, operations.as_bytes()).unwrap(),
        }
        let (bound, fence) = self.call(VM_BIND, &bind, &segments, None)?;
        assert_eq!((bound.vm_id, fence), (vm, None));
        Ok(())
    }

    pub(super) fn map_operation(object: u32, addr: u64, range: u64) -> DrmXeVmBindOp {
        DrmXeVmBindOp {
            op: DRM_XE_VM_BIND_OP_MAP,
            obj: object,
            addr,
            range,
            ..Default::default()
        }
    }

    pub(super) fn unmap_all(object: u32) -> DrmXeVmBindOp {
        DrmXeVmBindOp {
            op: DRM_XE_VM_BIND_OP_UNMAP_ALL,
            obj: object,
            ..Default::default()
        }
    }

    pub(super) fn close(&mut self, object: u32) {
        let close = GemCloseArgs {
            handle: object,
            pad: 0,
        };
        let (closed, fence) = self.call(GEM_CLOSE, &close, &[], None).unwrap();
        assert_eq!((closed.handle, fence), (object, None));
    }

    pub(super) fn queue(&mut self, vm: u32) -> u32 {
        let create = DrmXeExecQueueCreate {
            width: 1,
            num_placements: 1,
            vm_id: vm,
            ..Default::default()
        };
        let mut segments = no_extensions();
        ftlproxy_wire::segment::append(
            &mut segments,
            DrmXeEngineClassInstance::default().as_bytes(),
        )
        .unwrap();
        self.call(EXEC_QUEUE_CREATE, &create, &segments, None)
            .unwrap()
            .0
            .exec_queue_id
    }

    pub(super) fn exec(&mut self, queue: u32) -> Fence {
        let exec = DrmXeExec {
            exec_queue_id: queue,
            num_batch_buffer: 1,
            ..Default::default()
        };
        self.call(EXEC, &exec, &[], None).unwrap().1.unwrap()
    }

    pub(super) fn watch(&mut self, object: u32, offset: u64) -> Result<(), CallError> {
        let watch = Watch {
            watch: WatchId(9),
            object: ObjectId::new(object).unwrap(),
            offset,
            value: 1,
            mask: u64::MAX,
            compare: Compare::Equal,
            queue: None,
        };
        self.objects
            .watch(self.executor.as_mut(), &self.memory, watch)
    }

    pub(super) fn export(&mut self, object: u32, share: ShareId) -> Result<(), Failure> {
        let object = ObjectId::new(object).unwrap();
        self.objects.export(self.executor.as_mut(), object, share)
    }

    pub(super) fn import(&mut self, share: ShareId) -> Result<u32, Failure> {
        let imported = self.objects.import(self.executor.as_mut(), share)?;
        Ok(imported.get())
    }

    pub(super) fn seen(&self) -> Vec<RecordedRequest> {
        self.seen.take()
    }

    pub(super) fn forget_seen(&self) {
        self.seen.clear();
    }
}

pub(super) fn run(addr: u64, pages: u64) -> PageRun {
    PageRun {
        addr,
        len: pages * PAGE,
    }
}
