// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, Mutex, PoisonError};

use ftlproxy_backend_region::{Region, SessionIds};
use ftlproxy_backend_region_fake::{self as fake, Fake};
use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use vm_memory::{Bytes, GuestAddress, GuestMemoryMmap};

use ftlproxy_executor::CallError;
use ftlproxy_wire::pages::{self, PageRun};
use ftlproxy_wire::segment;
use ftlproxy_wire::session::{Executed, ObjectId, QueueId, SessionEvent};
use ftlproxy_wire::{Errno, SessionId, ShareId};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use ftlproxy_log::LogFile;
use tempfile::TempDir;

use ftlproxy_backend_objects::{Failure, Guest, HoldTimes, Objects, SessionPeers, Shares};
use ftlproxy_residency::Residency;
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_vendors_host::Vendor;
use ftlproxy_xe::nr::{
    EXEC, EXEC_QUEUE_CREATE, EXEC_QUEUE_DESTROY, GEM_CREATE, VM_BIND, VM_CREATE,
};

use super::recording_session::{RecordedRequest, RecordingSession};
use super::{GEM_CLOSE, MAP, PAGE_SIZE, RAM, RAM_LEN};
use crate::recorded_requests::RecordedRequests;
use crate::{HOST_PAGE, no_extensions, unshared, xe_vendor};

struct Held {
    memory: GuestMemoryMmap,
    watched: Arc<Mutex<(u64, usize)>>,
    seen: RecordedRequests<RecordedRequest>,
}

impl Held {
    fn bytes(&self) -> Vec<u8> {
        let (addr, len) = *self.watched.lock().unwrap_or_else(PoisonError::into_inner);
        let mut bytes = vec![0; len];
        self.memory
            .read_slice(&mut bytes, GuestAddress(addr))
            .unwrap();
        bytes
    }
}

impl Guest for Held {
    fn hold(&self) -> Result<(), Errno> {
        self.seen.push(RecordedRequest::Hold(self.bytes()));
        Ok(())
    }

    fn resume(&self, _: HoldTimes) {
        self.seen.push(RecordedRequest::Resume(self.bytes()));
    }
}

pub(super) struct Setup {
    pub(super) objects: Objects<Vendor>,
    pub(super) executor: RecordingSession,
    pub(super) memory: GuestMemoryMmap,
    pub(super) frontend: Arc<Fake>,
    pub(super) watched: Arc<Mutex<(u64, usize)>>,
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
        let log = LogFile::create(dir.path(), "test-objects")
            .unwrap()
            .log()
            .clone();
        let (region, frontend) = fake::region(16 * PAGE_SIZE, HOST_PAGE, &log);
        Device {
            memory: GuestMemoryMmap::from_ranges(&[(GuestAddress(RAM), RAM_LEN)]).unwrap(),
            region,
            frontend,
            log: Arc::new(dir),
        }
    }

    /// A session of the device, numbered `id`, whose objects share through `shares`.
    pub(super) fn session(
        &self,
        residency: Arc<dyn Residency>,
        id: SessionId,
        shares: Arc<Shares>,
    ) -> Setup {
        let release = |object| panic!("{object:?} was released");
        let ids = SessionIds {
            device: id,
            executor: id,
        };
        let region = self
            .region
            .session(0, ids, Box::new(fake::Running(release)));
        let executor = RecordingSession::default();
        let watched = Arc::default();
        let guest = Held {
            memory: self.memory.clone(),
            watched: Arc::clone(&watched),
            seen: executor.seen.clone(),
        };
        Setup {
            objects: Objects::new(
                xe_vendor(),
                residency,
                None,
                Some(region),
                Box::new(guest),
                SessionPeers {
                    shares,
                    listed: crate::listed_alone(),
                },
                Arc::default(),
            ),
            executor,
            memory: self.memory.clone(),
            frontend: self.frontend.clone(),
            watched,
            _log: self.log.clone(),
        }
    }
}

impl Setup {
    pub(super) fn new() -> Setup {
        Setup::with_residency(Arc::new(Mirrored))
    }

    pub(super) fn with_residency(residency: Arc<dyn Residency>) -> Setup {
        Device::new().session(residency, SessionId(1), unshared())
    }

    pub(super) fn without_region(&mut self) {
        let guest = Held {
            memory: self.memory.clone(),
            watched: Arc::clone(&self.watched),
            seen: self.executor.seen.clone(),
        };
        let residency = Arc::new(Mirrored);
        self.objects = Objects::new(
            xe_vendor(),
            residency,
            None,
            None,
            Box::new(guest),
            SessionPeers {
                shares: unshared(),
                listed: crate::listed_alone(),
            },
            Arc::default(),
        );
    }

    fn forward(
        &mut self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
        runs: Option<&[PageRun]>,
    ) -> Result<Executed<Vec<u8>>, Failure> {
        let mut list = Vec::new();
        if let Some(runs) = runs {
            pages::push(&mut list, runs).unwrap();
        }
        let forwarded = self.objects.call(
            &mut self.executor,
            &self.memory,
            ftlproxy_backend_objects::CallArgs {
                nr,
                args,
                segments,
                pages: &mut list,
                max_return_segments: u32::MAX,
            },
            |_| Ok(()),
        )?;
        let ftlproxy_backend_objects::Forwarded::Ready { executed, ended } = forwarded else {
            panic!("objects tests expect synchronous Forwarded::Ready");
        };
        assert_eq!(ended, []);
        let result = executed.called.result.as_ref();
        let returned_segments =
            result.map_err(|errno| Failure::Call(CallError::Refused(*errno)))?;
        assert!(returned_segments.is_empty(), "the call returns no segments");
        Ok(executed)
    }

    pub(super) fn call<T: IntoBytes + FromBytes + Immutable>(
        &mut self,
        nr: u32,
        args: &T,
        segments: &[u8],
        runs: Option<&[PageRun]>,
    ) -> Result<T, Failure> {
        let executed = self.forward(nr, args.as_bytes(), segments, runs)?;
        assert_eq!(executed.fence, None, "only an exec signals a point");
        Ok(T::read_from_bytes(&executed.called.args).unwrap())
    }

    pub(super) fn create(&mut self, runs: &[PageRun]) -> u32 {
        let create = DrmXeGemCreate {
            size: runs.iter().map(|run| run.len).sum(),
            placement: 1,
            cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
            ..Default::default()
        };
        let created = self.call(GEM_CREATE, &create, &no_extensions(), Some(runs));
        created.unwrap().handle
    }

    pub(super) fn create_in_vram(&mut self, pages: u64) -> u32 {
        let create = DrmXeGemCreate {
            size: pages * PAGE_SIZE,
            placement: 2,
            cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WC) },
            ..Default::default()
        };
        let created = self.call(GEM_CREATE, &create, &no_extensions(), None);
        created.unwrap().handle
    }

    pub(super) fn map(&mut self, object: u32) -> Result<u64, Failure> {
        let object = ObjectId::new(object).unwrap();
        self.objects.map(&mut self.executor, object)
    }

    pub(super) fn export(&mut self, object: u32, share: ShareId) -> Result<(), Failure> {
        let object = ObjectId::new(object).unwrap();
        self.objects.export(&mut self.executor, object, share)
    }

    pub(super) fn import(&mut self, share: ShareId) -> Result<u32, Failure> {
        let imported = self.objects.import(&mut self.executor, share)?;
        Ok(imported.get())
    }

    pub(super) fn vm(&mut self) -> u32 {
        let create = DrmXeVmCreate::default();
        self.call(VM_CREATE, &create, &[], None).unwrap().vm_id
    }

    pub(super) fn long_running_vm(&mut self) -> u32 {
        let create = DrmXeVmCreate {
            flags: DRM_XE_VM_CREATE_FLAG_LR_MODE,
            ..Default::default()
        };
        self.call(VM_CREATE, &create, &[], None).unwrap().vm_id
    }

    pub(super) fn bind(&mut self, vm: u32, op: u32, obj: u32, addr: u64, range: u64) {
        let mut bind = DrmXeVmBind {
            vm_id: vm,
            num_binds: 1,
            ..Default::default()
        };
        let one: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut bind.anon_1);
        (one.op, one.obj, one.addr, one.range) = (op, obj, addr, range);
        assert_eq!(self.call(VM_BIND, &bind, &[], None).unwrap().vm_id, vm);
    }

    pub(super) fn queue(&mut self, vm: u32) -> QueueId {
        self.try_queue(vm).unwrap()
    }

    pub(super) fn try_queue(&mut self, vm: u32) -> Result<QueueId, Failure> {
        let create = DrmXeExecQueueCreate {
            width: 1,
            num_placements: 1,
            vm_id: vm,
            ..Default::default()
        };
        let mut segments = no_extensions();
        let engine = DrmXeEngineClassInstance::default();
        segment::append(&mut segments, engine.as_bytes()).unwrap();
        let created = self.call(EXEC_QUEUE_CREATE, &create, &segments, None)?;
        Ok(QueueId::new(created.exec_queue_id).unwrap())
    }

    pub(super) fn exec(&mut self, queue: QueueId) {
        self.submit(queue, 1, None);
    }

    pub(super) fn submit(&mut self, queue: QueueId, batches: u16, user_fence: Option<(u64, u64)>) {
        self.try_submit(queue, batches, user_fence).unwrap();
    }

    pub(super) fn try_submit(
        &mut self,
        queue: QueueId,
        batches: u16,
        user_fence: Option<(u64, u64)>,
    ) -> Result<(), Failure> {
        let mut exec = DrmXeExec {
            exec_queue_id: queue.get(),
            num_batch_buffer: batches,
            address: 0x10_0000,
            ..Default::default()
        };
        let mut segments = Vec::new();
        if let Some((addr, value)) = user_fence {
            let mut sync = DrmXeSync {
                type_: DRM_XE_SYNC_TYPE_USER_FENCE,
                flags: DRM_XE_SYNC_FLAG_SIGNAL,
                timeline_value: value,
                ..Default::default()
            };
            sync.anon_1.bindgen_union_field = [addr];
            segment::append(&mut segments, sync.as_bytes()).unwrap();
            exec.num_syncs = 1;
        }
        let executed = self.forward(EXEC, exec.as_bytes(), &segments, None)?;
        assert!(
            executed.fence.is_none_or(|fence| fence.queue == queue),
            "an exec signals a point of its own queue, if any"
        );
        Ok(())
    }

    pub(super) fn destroy(&mut self, queue: QueueId) {
        assert_eq!(self.try_destroy(queue).unwrap(), Vec::new());
    }

    pub(super) fn try_destroy(&mut self, queue: QueueId) -> Result<Vec<SessionEvent>, Failure> {
        let destroy = DrmXeExecQueueDestroy {
            exec_queue_id: queue.get(),
            ..Default::default()
        };
        let mut no_pages = Vec::new();
        let forwarded = self.objects.call(
            &mut self.executor,
            &self.memory,
            ftlproxy_backend_objects::CallArgs {
                nr: EXEC_QUEUE_DESTROY,
                args: destroy.as_bytes(),
                segments: &[],
                pages: &mut no_pages,
                max_return_segments: u32::MAX,
            },
            |_| Ok(()),
        )?;
        let ftlproxy_backend_objects::Forwarded::Ready { ended, .. } = forwarded else {
            panic!("queue destroy expects Forwarded::Ready");
        };
        Ok(ended)
    }

    pub(super) fn close(&mut self, object: u32) {
        let close = GemCloseArgs {
            handle: object,
            pad: 0,
        };
        let closed = self.call(GEM_CLOSE, &close, &[], None).unwrap();
        assert_eq!(closed.handle, object);
    }

    pub(super) fn guest(&self, addr: u64, len: usize) -> Vec<u8> {
        let mut bytes = vec![0; len];
        self.memory
            .read_slice(&mut bytes, GuestAddress(addr))
            .unwrap();
        bytes
    }

    pub(super) fn report(&mut self, events: &[SessionEvent]) -> Vec<SessionEvent> {
        let memory = self.memory.clone();
        let reported = self
            .objects
            .reported(&mut self.executor, &memory, events.to_vec());
        reported.unwrap()
    }

    pub(super) fn seen(&mut self) -> Vec<RecordedRequest> {
        self.executor.seen.take()
    }

    pub(super) fn forget_seen(&mut self) {
        self.executor.seen.clear();
    }
}

pub(super) struct LongRunning {
    pub(super) setup: Setup,
    pub(super) vm: u32,
    pub(super) fence: u32,
    pub(super) buffer: u32,
    pub(super) queue: QueueId,
}

pub(super) fn long_running() -> LongRunning {
    let mut setup = Setup::new();
    let fence = setup.create(&[run(RAM, 1)]);
    let buffer = setup.create(&[run(RAM + 0x1000, 1)]);
    let vm = setup.long_running_vm();
    setup.bind(vm, MAP, fence, 0x1_0000, PAGE_SIZE);
    setup.bind(vm, MAP, buffer, 0x2_0000, PAGE_SIZE);
    let queue = setup.queue(vm);
    setup.forget_seen();
    LongRunning {
        setup,
        vm,
        fence,
        buffer,
        queue,
    }
}

pub(super) fn run(addr: u64, pages: u64) -> PageRun {
    PageRun {
        addr,
        len: pages * PAGE_SIZE,
    }
}
