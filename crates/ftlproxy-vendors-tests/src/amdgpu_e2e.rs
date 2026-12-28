// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::fs::File;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::slice;
use std::sync::{Arc, Mutex, mpsc};

use ftlproxy_amdgpu::{Amdgpu, DRIVER_NAME, info_query, nr};
use ftlproxy_backend_objects::{Objects, SessionPeers, Shares};
use ftlproxy_core::driver::{Condition, Driver, GuestServices, Rewrite};
use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_core::policy::{HostRewrite, Policy};
use ftlproxy_core::rewrite::{ClockId, SystemMemory};
use ftlproxy_core::walk::Registry;
use ftlproxy_exec_local::{LocalSession, NodeFile, SessionTables};
use ftlproxy_executor::Session;
use ftlproxy_host_driver::{DeviceFile, Mapped, Node, page_size};
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_uapi::drm::{
    DRM_IOCTL_GEM_CLOSE, DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_DESTROY,
    DRM_IOCTL_SYNCOBJ_EVENTFD, DRM_IOCTL_SYNCOBJ_QUERY, DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL,
    DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT,
};
use ftlproxy_uapi::ioc_size;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_BO_LIST_OP_UPDATE, AMDGPU_CHUNK_ID_BO_HANDLES, AMDGPU_CHUNK_ID_IB,
    AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL, AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT,
    AMDGPU_CTX_OP_ALLOC_CTX, AMDGPU_CTX_OP_FREE_CTX, AMDGPU_CTX_OP_QUERY_STATE,
    AMDGPU_CTX_PRIORITY_HIGH, AMDGPU_CTX_PRIORITY_NORMAL, AMDGPU_CTX_PRIORITY_VERY_HIGH,
    AMDGPU_GEM_CREATE_VM_ALWAYS_VALID, AMDGPU_GEM_DOMAIN_GTT, AMDGPU_GEM_DOMAIN_VRAM,
    AMDGPU_HW_IP_GFX, AMDGPU_IDS_FLAGS_FUSION, AMDGPU_IDS_FLAGS_TMZ, AMDGPU_INFO_DEV_INFO,
    AMDGPU_INFO_MEMORY, AMDGPU_INFO_UQ_FW_AREAS, AMDGPU_VA_OP_CLEAR, AMDGPU_VA_OP_MAP,
    AMDGPU_VM_PAGE_READABLE, AMDGPU_VM_PAGE_WRITEABLE, DRM_IOCTL_AMDGPU_CS, DRM_IOCTL_AMDGPU_CTX,
    DRM_IOCTL_AMDGPU_GEM_CREATE, DRM_IOCTL_AMDGPU_GEM_VA, DRM_IOCTL_AMDGPU_INFO, DrmAmdgpuBoList,
    DrmAmdgpuBoListEntry, DrmAmdgpuBoListIn, DrmAmdgpuCs, DrmAmdgpuCsChunk, DrmAmdgpuCsChunkIb,
    DrmAmdgpuCsChunkSyncobj, DrmAmdgpuCsIn, DrmAmdgpuCsOut, DrmAmdgpuCtx, DrmAmdgpuCtxIn,
    DrmAmdgpuCtxOutBindgenTy1, DrmAmdgpuGemCreate, DrmAmdgpuGemCreateIn, DrmAmdgpuGemCreateOut,
    DrmAmdgpuGemMmap, DrmAmdgpuGemMmapIn, DrmAmdgpuGemMmapOut, DrmAmdgpuGemVa, DrmAmdgpuHeapInfo,
    DrmAmdgpuInfo, DrmAmdgpuInfoDevice, DrmAmdgpuMemoryInfo,
};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::session::{QueueId, SessionEvent};
use ftlproxy_wire::{Errno, SessionId};
use vm_memory::{GuestAddress, GuestMemoryMmap};
use zerocopy::{FromBytes, IntoBytes};

#[derive(Default)]
struct State {
    next_bo: u32,
    next_ctx: u32,
    next_syncobj: u32,
    bos: BTreeSet<u32>,
    ctxs: BTreeSet<u32>,
    syncobjs: BTreeSet<u32>,
    va_ops: Vec<(u32, u32, u64, u64)>,
    cs_ib_vas: Vec<u64>,
    cs_bo_handles: Vec<Vec<u32>>,
    cs_waits: Vec<(u32, u64)>,
    cs_signals: Vec<(u32, u64)>,
}

struct AmdgpuFakeNode {
    state: Mutex<State>,
    memory_info: DrmAmdgpuMemoryInfo,
    dev_info: DrmAmdgpuInfoDevice,
}

impl AmdgpuFakeNode {
    fn new() -> Arc<Self> {
        Arc::new(AmdgpuFakeNode {
            state: Mutex::new(State {
                next_bo: 500,
                next_ctx: 800,
                next_syncobj: 900,
                ..State::default()
            }),
            memory_info: DrmAmdgpuMemoryInfo {
                vram: DrmAmdgpuHeapInfo {
                    total_heap_size: 16 << 30,
                    usable_heap_size: 15 << 30,
                    heap_usage: 1 << 30,
                    max_allocation: 12 << 30,
                },
                cpu_accessible_vram: DrmAmdgpuHeapInfo {
                    total_heap_size: 16 << 30,
                    usable_heap_size: 15 << 30,
                    heap_usage: 1 << 30,
                    max_allocation: 12 << 30,
                },
                gtt: DrmAmdgpuHeapInfo {
                    total_heap_size: 64 << 30,
                    usable_heap_size: 60 << 30,
                    heap_usage: 8 << 30,
                    max_allocation: 32 << 30,
                },
            },
            dev_info: DrmAmdgpuInfoDevice {
                device_id: 0x744c,
                ids_flags: u64::from(AMDGPU_IDS_FLAGS_FUSION | AMDGPU_IDS_FLAGS_TMZ),
                userq_ip_mask: 0x3,
                ..Default::default()
            },
        })
    }
}

/// # Safety
///
/// `ptr` must point to `count` initialized `T` values allocated by `Rebuild`.
unsafe fn read_structs<T: FromBytes + Copy>(ptr: u64, count: usize) -> Vec<T> {
    let bytes = count * size_of::<T>();
    // SAFETY: caller guarantees `ptr` points to `count` valid `T` values.
    let slice = unsafe { slice::from_raw_parts(ptr as *const u8, bytes) };
    slice
        .chunks_exact(size_of::<T>())
        .map(|chunk| T::read_from_bytes(chunk).unwrap())
        .collect()
}

unsafe fn handle_cs(state: &mut State, bytes: &mut [u8]) {
    let cs = DrmAmdgpuCsIn::read_from_bytes(bytes).unwrap();
    assert!(state.ctxs.contains(&cs.ctx_id));
    // SAFETY: `Rebuild` allocated a pointer table of `num_chunks` pointers.
    let chunk_ptrs = unsafe { read_structs::<u64>(cs.chunks, cs.num_chunks as usize) };
    for chunk_ptr in chunk_ptrs {
        // SAFETY: each table entry points to a rebuilt `DrmAmdgpuCsChunk`.
        let [chunk]: [DrmAmdgpuCsChunk; 1] =
            unsafe { read_structs::<DrmAmdgpuCsChunk>(chunk_ptr, 1) }
                .try_into()
                .unwrap();
        match chunk.chunk_id {
            AMDGPU_CHUNK_ID_IB => {
                // SAFETY: rebuilt `IB` payload holds one `DrmAmdgpuCsChunkIb`.
                let [ib]: [DrmAmdgpuCsChunkIb; 1] =
                    unsafe { read_structs::<DrmAmdgpuCsChunkIb>(chunk.chunk_data, 1) }
                        .try_into()
                        .unwrap();
                state.cs_ib_vas.push(ib.va_start);
            }
            AMDGPU_CHUNK_ID_BO_HANDLES => {
                // SAFETY: rebuilt `BO_HANDLES` payload holds one `DrmAmdgpuBoListIn`.
                let [list]: [DrmAmdgpuBoListIn; 1] =
                    unsafe { read_structs::<DrmAmdgpuBoListIn>(chunk.chunk_data, 1) }
                        .try_into()
                        .unwrap();
                // SAFETY: rebuilt `bo_info_ptr` holds `bo_number` entries.
                let entries = unsafe {
                    read_structs::<DrmAmdgpuBoListEntry>(list.bo_info_ptr, list.bo_number as usize)
                };
                let handles: Vec<u32> = entries
                    .iter()
                    .map(|entry| {
                        assert!(state.bos.contains(&entry.bo_handle));
                        entry.bo_handle
                    })
                    .collect();
                state.cs_bo_handles.push(handles);
            }
            AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT => {
                let count = (chunk.length_dw as usize * 4) / size_of::<DrmAmdgpuCsChunkSyncobj>();
                // SAFETY: rebuilt syncobj payload holds `count` entries.
                let waits =
                    unsafe { read_structs::<DrmAmdgpuCsChunkSyncobj>(chunk.chunk_data, count) };
                for wait in waits {
                    assert!(state.syncobjs.contains(&wait.handle));
                    state.cs_waits.push((wait.handle, wait.point));
                }
            }
            AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL => {
                let count = (chunk.length_dw as usize * 4) / size_of::<DrmAmdgpuCsChunkSyncobj>();
                // SAFETY: rebuilt syncobj payload holds `count` entries.
                let signals =
                    unsafe { read_structs::<DrmAmdgpuCsChunkSyncobj>(chunk.chunk_data, count) };
                for sig in signals {
                    assert!(state.syncobjs.contains(&sig.handle));
                    state.cs_signals.push((sig.handle, sig.point));
                }
            }
            other => panic!("unexpected chunk id {other}"),
        }
    }
    let out = DrmAmdgpuCsOut {
        handle: 0xdead_beef,
    };
    bytes[..size_of::<DrmAmdgpuCsOut>()].copy_from_slice(out.as_bytes());
}

impl DeviceFile for AmdgpuFakeNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: `LocalSession` passes argument structs sized by `ioc_size(cmd)`.
        let bytes = unsafe { slice::from_raw_parts_mut(arg.cast::<u8>(), ioc_size(cmd)) };
        let mut state = self.state.lock().unwrap();
        match cmd {
            DRM_IOCTL_AMDGPU_GEM_CREATE => {
                let input = DrmAmdgpuGemCreateIn::read_from_bytes(bytes).unwrap();
                assert!(input.bo_size > 0);
                let handle = state.next_bo;
                state.next_bo += 1;
                assert!(state.bos.insert(handle));
                let out = DrmAmdgpuGemCreateOut { handle, pad: 0 };
                bytes[..size_of::<DrmAmdgpuGemCreateOut>()].copy_from_slice(out.as_bytes());
                Ok(())
            }
            DRM_IOCTL_GEM_CLOSE => {
                let close = GemCloseArgs::read_from_bytes(bytes).unwrap();
                assert!(state.bos.remove(&close.handle));
                Ok(())
            }
            DRM_IOCTL_AMDGPU_CTX => {
                let input = DrmAmdgpuCtxIn::read_from_bytes(bytes).unwrap();
                match input.op {
                    AMDGPU_CTX_OP_ALLOC_CTX => {
                        let ctx_id = state.next_ctx;
                        state.next_ctx += 1;
                        assert!(state.ctxs.insert(ctx_id));
                        let out = DrmAmdgpuCtxOutBindgenTy1 { ctx_id, pad: 0 };
                        bytes[..size_of::<DrmAmdgpuCtxOutBindgenTy1>()]
                            .copy_from_slice(out.as_bytes());
                        Ok(())
                    }
                    AMDGPU_CTX_OP_FREE_CTX => {
                        assert!(state.ctxs.remove(&input.ctx_id));
                        Ok(())
                    }
                    other => panic!("unexpected ctx op {other}"),
                }
            }
            DRM_IOCTL_AMDGPU_GEM_VA => {
                let va = DrmAmdgpuGemVa::read_from_bytes(bytes).unwrap();
                if va.handle != 0 {
                    assert!(state.bos.contains(&va.handle));
                }
                state
                    .va_ops
                    .push((va.operation, va.handle, va.va_address, va.map_size));
                Ok(())
            }
            DRM_IOCTL_AMDGPU_CS => {
                // SAFETY: `LocalSession` rebuilt the CS chunk tree in host memory.
                unsafe { handle_cs(&mut state, bytes) };
                Ok(())
            }
            DRM_IOCTL_AMDGPU_INFO => {
                let info = DrmAmdgpuInfo::read_from_bytes(bytes).unwrap();
                let src = match info.query {
                    AMDGPU_INFO_MEMORY => self.memory_info.as_bytes(),
                    AMDGPU_INFO_DEV_INFO => self.dev_info.as_bytes(),
                    other => panic!("unexpected info query {other}"),
                };
                let len = info.return_size as usize;
                // SAFETY: `Rebuild` allocated `return_size` bytes at `return_pointer`.
                let dst = unsafe { slice::from_raw_parts_mut(info.return_pointer as *mut u8, len) };
                dst.copy_from_slice(&src[..len]);
                Ok(())
            }
            DRM_IOCTL_SYNCOBJ_CREATE => {
                let handle = state.next_syncobj;
                state.next_syncobj += 1;
                assert!(state.syncobjs.insert(handle));
                bytes[0..4].copy_from_slice(handle.as_bytes());
                Ok(())
            }
            DRM_IOCTL_SYNCOBJ_DESTROY => {
                let (handle, _) = u32::read_from_prefix(bytes).unwrap();
                assert!(state.syncobjs.remove(&handle));
                Ok(())
            }
            DRM_IOCTL_SYNCOBJ_EVENTFD
            | DRM_IOCTL_SYNCOBJ_QUERY
            | DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT
            | DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL => Ok(()),
            other => panic!("unexpected ioctl {other:#x}"),
        }
    }
}

impl Node for AmdgpuFakeNode {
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

struct LocalGuestServices(BTreeMap<u32, u64>);

impl GuestServices for LocalGuestServices {
    fn mmap_offset(&mut self, handle: u32) -> Result<u64, Errno> {
        self.0.get(&handle).copied().ok_or(Errno::ENOENT)
    }
    fn check_queue(&mut self, _: QueueId) -> Result<(), Errno> {
        unreachable!()
    }
    fn queue_banned(&mut self, _: QueueId) -> Result<bool, Errno> {
        unreachable!()
    }
    fn clock(&mut self, _: ClockId) -> Result<u64, Errno> {
        unreachable!()
    }
    fn ticks(&mut self, _: i64, _: bool) -> u64 {
        unreachable!()
    }
    fn wait(&mut self, _: u64, _: Condition, _: Option<QueueId>, _: u64) -> Result<(), Errno> {
        unreachable!()
    }
}

fn encode_segments(items: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for item in items {
        let len = u32::try_from(item.len()).unwrap();
        segment::push(&mut out, len).unwrap().copy_from_slice(item);
    }
    out
}

struct Harness {
    vendor: Vendor,
    node: Arc<AmdgpuFakeNode>,
    session: Box<dyn Session>,
    objects: Objects<Vendor>,
    memory: GuestMemoryMmap<()>,
    events: mpsc::Receiver<SessionEvent>,
}

impl Harness {
    fn new() -> Self {
        let vendor = Vendor::from_drm_name(DRIVER_NAME.as_bytes()).unwrap();
        let node = AmdgpuFakeNode::new();
        let (sender, events) = mpsc::channel::<SessionEvent>();
        let node_file = NodeFile {
            node: node.clone(),
            file: Arc::new(File::open("/dev/null").unwrap()),
        };
        let session: Box<dyn Session> = Box::new(
            LocalSession::new(
                SessionId(1),
                vendor,
                node_file,
                Arc::new(move |event| sender.send(event).unwrap()),
                None,
                page_size(),
                SessionTables::default(),
            )
            .unwrap(),
        );
        let objects = Objects::new(
            vendor,
            Arc::new(Mirrored),
            None,
            None,
            Box::new(crate::NoHold),
            SessionPeers {
                shares: Arc::new(Shares::new(Arc::new(|_| {}))),
                listed: crate::listed_alone(),
            },
            Arc::default(),
        );
        let memory = GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 1 << 20)]).unwrap();
        Self {
            vendor,
            node,
            session,
            objects,
            memory,
            events,
        }
    }

    fn call_with_pages(
        &mut self,
        ioctl_nr: u32,
        args: &[u8],
        segments: &[u8],
        pages: &mut [u8],
    ) -> ftlproxy_wire::session::Executed<Vec<u8>> {
        let forwarded = self
            .objects
            .call(
                &mut *self.session,
                &self.memory,
                ftlproxy_backend_objects::CallArgs {
                    nr: ioctl_nr,
                    args,
                    segments,
                    pages,
                    max_return_segments: u32::MAX,
                },
                |_| Ok(()),
            )
            .unwrap();
        let executed = match forwarded {
            ftlproxy_backend_objects::Forwarded::Ready { executed, .. } => executed,
            ftlproxy_backend_objects::Forwarded::DeferredBind { executed, bind, .. } => {
                bind.wait().unwrap();
                executed
            }
            ftlproxy_backend_objects::Forwarded::Concurrent { call, .. } => {
                call.run(&ftlproxy_executor::CancelFlag::new()).unwrap()
            }
        };
        assert!(executed.called.result.is_ok());
        executed
    }

    fn call_ok(
        &mut self,
        ioctl_nr: u32,
        args: &[u8],
        segments: &[u8],
    ) -> ftlproxy_wire::session::Executed<Vec<u8>> {
        self.call_with_pages(ioctl_nr, args, segments, &mut [])
    }

    fn call_errno(&mut self, ioctl_nr: u32, args: &[u8], segments: &[u8]) -> Errno {
        let forwarded = match self.objects.call(
            &mut *self.session,
            &self.memory,
            ftlproxy_backend_objects::CallArgs {
                nr: ioctl_nr,
                args,
                segments,
                pages: &mut [],
                max_return_segments: u32::MAX,
            },
            |_| Ok(()),
        ) {
            Ok(forwarded) => forwarded,
            Err(failure) => return failure.errno(),
        };
        let executed = match forwarded {
            ftlproxy_backend_objects::Forwarded::Ready { executed, .. }
            | ftlproxy_backend_objects::Forwarded::DeferredBind { executed, .. } => executed,
            ftlproxy_backend_objects::Forwarded::Concurrent { call, .. } => {
                match call.run(&ftlproxy_executor::CancelFlag::new()) {
                    Ok(executed) => executed,
                    Err(error) => return error.errno(),
                }
            }
        };
        executed.called.result.unwrap_err()
    }

    fn create_bo(&mut self, domains: u64, domain_flags: u64, with_guest_page: bool) -> u32 {
        let page = page_size().get();
        let mut args = DrmAmdgpuGemCreate::default();
        let input: &mut DrmAmdgpuGemCreateIn = zerocopy::transmute_mut!(&mut args);
        *input = DrmAmdgpuGemCreateIn {
            bo_size: page,
            alignment: page,
            domains,
            domain_flags,
        };
        let mut pages = Vec::new();
        if with_guest_page {
            ftlproxy_wire::pages::push(
                &mut pages,
                &[ftlproxy_wire::pages::PageRun { addr: 0, len: page }],
            )
            .unwrap();
        }
        let executed = self.call_with_pages(nr::GEM_CREATE, args.as_bytes(), &[], &mut pages);
        let out = DrmAmdgpuGemCreateOut::read_from_prefix(&executed.called.args)
            .unwrap()
            .0;
        assert_ne!(out.handle, 0);
        out.handle
    }

    fn alloc_ctx(&mut self) -> u32 {
        let mut args = DrmAmdgpuCtx::default();
        let input: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut args);
        *input = DrmAmdgpuCtxIn {
            op: AMDGPU_CTX_OP_ALLOC_CTX,
            flags: 0,
            ctx_id: 0,
            priority: AMDGPU_CTX_PRIORITY_NORMAL.cast_signed(),
        };
        let executed = self.call_ok(nr::CTX, args.as_bytes(), &[]);
        let out = DrmAmdgpuCtxOutBindgenTy1::read_from_prefix(&executed.called.args)
            .unwrap()
            .0;
        assert_ne!(out.ctx_id, 0);
        out.ctx_id
    }

    fn submit_cs_pair(&mut self, ctx_id: u32, bo_id: u32) {
        let ib_chunk = DrmAmdgpuCsChunk {
            chunk_id: AMDGPU_CHUNK_ID_IB,
            length_dw: 8,
            chunk_data: 0,
        };
        let ib_data = DrmAmdgpuCsChunkIb {
            pad: 0,
            flags: 0,
            va_start: 0x40_0000,
            ib_bytes: 64,
            ip_type: AMDGPU_HW_IP_GFX,
            ip_instance: 0,
            ring: 0,
        };
        let bo_handles_chunk = DrmAmdgpuCsChunk {
            chunk_id: AMDGPU_CHUNK_ID_BO_HANDLES,
            length_dw: 6,
            chunk_data: 0,
        };
        let bo_list_in = DrmAmdgpuBoListIn {
            operation: u32::MAX,
            list_handle: u32::MAX,
            bo_number: 1,
            bo_info_size: 8,
            bo_info_ptr: 0,
        };
        let bo_entry = DrmAmdgpuBoListEntry {
            bo_handle: bo_id,
            bo_priority: 0,
        };
        let first_chunks: Vec<u8> = [ib_chunk, bo_handles_chunk]
            .iter()
            .flat_map(|c| c.as_bytes().iter().copied())
            .collect();
        let first_segments = encode_segments(&[
            &first_chunks,
            ib_data.as_bytes(),
            bo_list_in.as_bytes(),
            bo_entry.as_bytes(),
        ]);
        let mut cs_args = DrmAmdgpuCs::default();
        let cs_in: &mut DrmAmdgpuCsIn = zerocopy::transmute_mut!(&mut cs_args);
        *cs_in = DrmAmdgpuCsIn {
            ctx_id,
            bo_list_handle: 0,
            num_chunks: 2,
            flags: 0,
            chunks: 0,
        };
        let first = self.call_ok(nr::CS, cs_args.as_bytes(), &first_segments);
        assert_eq!(
            DrmAmdgpuCsOut::read_from_prefix(&first.called.args)
                .unwrap()
                .0
                .handle,
            0xdead_beef
        );
        let first_fence = first.fence.unwrap();

        let wait_chunk = DrmAmdgpuCsChunk {
            chunk_id: AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT,
            length_dw: 4,
            chunk_data: 0,
        };
        let wait_entry = DrmAmdgpuCsChunkSyncobj {
            handle: first_fence.queue.get(),
            flags: 0,
            point: first_fence.point.get(),
        };
        let second_chunks: Vec<u8> = [ib_chunk, wait_chunk]
            .iter()
            .flat_map(|c| c.as_bytes().iter().copied())
            .collect();
        let second_segments =
            encode_segments(&[&second_chunks, ib_data.as_bytes(), wait_entry.as_bytes()]);
        let second = self.call_ok(nr::CS, cs_args.as_bytes(), &second_segments);
        assert!(second.fence.is_some());

        let state = self.node.state.lock().unwrap();
        assert_eq!(state.cs_ib_vas, [0x40_0000, 0x40_0000]);
        assert_eq!(state.cs_bo_handles, [vec![501]]);
        assert_eq!(state.cs_waits.len(), 1);
        assert_eq!(state.cs_waits[0].1, first_fence.point.get());
        assert_eq!(state.cs_signals.len(), 2);
    }

    fn verify_info_rewrites(&mut self) {
        let info_mem = DrmAmdgpuInfo {
            return_pointer: 0,
            return_size: u32::try_from(size_of::<DrmAmdgpuMemoryInfo>()).unwrap(),
            query: AMDGPU_INFO_MEMORY,
            ..Default::default()
        };
        let executed = self.call_ok(nr::INFO, info_mem.as_bytes(), &[]);
        let mut returned_seg = executed.called.result.unwrap();
        let mem_bytes = Segments::new(&mut returned_seg).next().unwrap().unwrap();
        let Rewrite::SystemMemory(rewrite) =
            Amdgpu.rewrite(info_query(AMDGPU_INFO_MEMORY)).unwrap()
        else {
            panic!("expected SystemMemory rewrite");
        };
        rewrite(
            mem_bytes,
            SystemMemory {
                total: 4 << 30,
                used: 1 << 30,
            },
        )
        .unwrap();
        let decoded_mem = DrmAmdgpuMemoryInfo::read_from_bytes(mem_bytes).unwrap();
        assert_eq!(decoded_mem.vram.total_heap_size, 16 << 30);
        assert_eq!(decoded_mem.gtt.total_heap_size, 4 << 30);

        let info_dev = DrmAmdgpuInfo {
            return_pointer: 0,
            return_size: u32::try_from(size_of::<DrmAmdgpuInfoDevice>()).unwrap() + 8,
            query: AMDGPU_INFO_DEV_INFO,
            ..Default::default()
        };
        let executed = self.call_ok(nr::INFO, info_dev.as_bytes(), &[]);
        let mut returned_dev = executed.called.result.unwrap();
        let dev_bytes = Segments::new(&mut returned_dev).next().unwrap().unwrap();
        let operation = self
            .vendor
            .operation(nr::INFO, info_dev.as_bytes())
            .unwrap();
        let HostRewrite::Data(host_rewrite) = self.vendor.host_rewrite(operation).unwrap() else {
            panic!("expected HostRewrite::Data for DEV_INFO");
        };
        host_rewrite(dev_bytes).unwrap();
        let decoded_dev = DrmAmdgpuInfoDevice::read_from_bytes(dev_bytes).unwrap();
        assert_eq!(decoded_dev.device_id, 0x744c);
        assert_eq!(decoded_dev.ids_flags, u64::from(AMDGPU_IDS_FLAGS_FUSION));
        assert_eq!(decoded_dev.userq_ip_mask, 0);
    }
}

#[test]
fn amdgpu_end_to_end_forward_exec_and_rewrites() {
    let mut h = Harness::new();
    let page = page_size().get();

    // 1. Create GTT object and VRAM object with VM_ALWAYS_VALID (both Residence::Host).
    assert_ne!(h.create_bo(u64::from(AMDGPU_GEM_DOMAIN_GTT), 0, false), 0);
    let vram_id = h.create_bo(
        u64::from(AMDGPU_GEM_DOMAIN_VRAM),
        u64::from(AMDGPU_GEM_CREATE_VM_ALWAYS_VALID),
        false,
    );

    // 2. Local GEM_MMAP handler on Amdgpu guest Driver.
    let mut mmap_args = DrmAmdgpuGemMmap::default();
    let mmap_in: &mut DrmAmdgpuGemMmapIn = zerocopy::transmute_mut!(&mut mmap_args);
    *mmap_in = DrmAmdgpuGemMmapIn {
        handle: vram_id,
        pad: 0,
    };
    let mut guest_services = LocalGuestServices(BTreeMap::from([(vram_id, 0x5_0000_0000)]));
    assert_eq!(
        Amdgpu.local(nr::GEM_MMAP, mmap_args.as_mut_bytes(), &mut guest_services),
        Some(Ok(()))
    );
    let mmap_out: &DrmAmdgpuGemMmapOut = zerocopy::transmute_ref!(&mmap_args);
    assert_eq!(mmap_out.addr_ptr, 0x5_0000_0000);

    // 3. Allocate a context (queue) via CTX ALLOC_CTX.
    let ctx_id = h.alloc_ctx();

    // 4. Map the VRAM BO into the implicit file VM via GEM_VA MAP.
    let va_map = DrmAmdgpuGemVa {
        handle: vram_id,
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE,
        va_address: 0x40_0000,
        offset_in_bo: 0,
        map_size: page,
        ..Default::default()
    };
    drop(h.call_ok(nr::GEM_VA, va_map.as_bytes(), &[]));

    // 5. Submit two CS ioctls with IB, BO_HANDLES, and timeline wait/signal syncobjs.
    h.submit_cs_pair(ctx_id, vram_id);

    // 6. INFO queries: MEMORY guest rewrite and DEV_INFO host policy rewrite.
    h.verify_info_rewrites();

    // 7. GEM_VA CLEAR and CTX FREE_CTX.
    let va_clear = DrmAmdgpuGemVa {
        handle: 0,
        operation: AMDGPU_VA_OP_CLEAR,
        flags: 0,
        va_address: 0x40_0000,
        offset_in_bo: 0,
        map_size: page,
        ..Default::default()
    };
    drop(h.call_ok(nr::GEM_VA, va_clear.as_bytes(), &[]));

    let mut ctx_free = DrmAmdgpuCtx::default();
    let free_in: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut ctx_free);
    *free_in = DrmAmdgpuCtxIn {
        op: AMDGPU_CTX_OP_FREE_CTX,
        flags: 0,
        ctx_id,
        priority: 0,
    };
    drop(h.call_ok(nr::CTX, ctx_free.as_bytes(), &[]));

    let state = h.node.state.lock().unwrap();
    assert_eq!(state.ctxs.len(), 0);
    assert_eq!(
        state.va_ops,
        [
            (AMDGPU_VA_OP_MAP, 501, 0x40_0000, page),
            (AMDGPU_VA_OP_CLEAR, 0, 0x40_0000, page),
        ]
    );
    drop(state);
    drop(h.session);
    assert!(h.events.try_recv().is_err());
}

#[test]
fn amdgpu_e2e_denials_and_refusals_preserve_driver_errnos() {
    let mut h = Harness::new();
    let page = page_size().get();

    let ctx_args = |op, ctx_id, priority| {
        let mut args = DrmAmdgpuCtx::default();
        let input: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut args);
        *input = DrmAmdgpuCtxIn {
            op,
            flags: 0,
            ctx_id,
            priority,
        };
        args
    };

    for priority in [
        AMDGPU_CTX_PRIORITY_HIGH.cast_signed(),
        AMDGPU_CTX_PRIORITY_VERY_HIGH.cast_signed(),
    ] {
        let alloc = ctx_args(AMDGPU_CTX_OP_ALLOC_CTX, 0, priority);
        assert_eq!(h.call_errno(nr::CTX, alloc.as_bytes(), &[]), Errno::EACCES);
    }
    let bad_priority = ctx_args(AMDGPU_CTX_OP_ALLOC_CTX, 0, 123);
    assert_eq!(
        h.call_errno(nr::CTX, bad_priority.as_bytes(), &[]),
        Errno::EINVAL
    );
    assert_ne!(h.alloc_ctx(), 0);

    let uq_info = DrmAmdgpuInfo {
        return_pointer: 0,
        return_size: 16,
        query: AMDGPU_INFO_UQ_FW_AREAS,
        ..Default::default()
    };
    assert_eq!(
        h.call_errno(nr::INFO, uq_info.as_bytes(), &[]),
        Errno::EOPNOTSUPP
    );

    for op in [AMDGPU_CTX_OP_FREE_CTX, AMDGPU_CTX_OP_QUERY_STATE] {
        let unknown = ctx_args(op, 999, 0);
        assert_eq!(
            h.call_errno(nr::CTX, unknown.as_bytes(), &[]),
            Errno::EINVAL
        );
    }
    let mut cs_unknown = DrmAmdgpuCs::default();
    let cs_in: &mut DrmAmdgpuCsIn = zerocopy::transmute_mut!(&mut cs_unknown);
    *cs_in = DrmAmdgpuCsIn {
        ctx_id: 999,
        bo_list_handle: 0,
        num_chunks: 0,
        flags: 0,
        chunks: 0,
    };
    assert_eq!(
        h.call_errno(nr::CS, cs_unknown.as_bytes(), &[]),
        Errno::EINVAL
    );

    let va_no_bo = DrmAmdgpuGemVa {
        handle: 0,
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE,
        va_address: 0x40_0000,
        offset_in_bo: 0,
        map_size: page,
        ..Default::default()
    };
    assert_eq!(
        h.call_errno(nr::GEM_VA, va_no_bo.as_bytes(), &[]),
        Errno::ENOENT
    );

    let mut bo_list_update = DrmAmdgpuBoList::default();
    let bo_list_in: &mut DrmAmdgpuBoListIn = zerocopy::transmute_mut!(&mut bo_list_update);
    *bo_list_in = DrmAmdgpuBoListIn {
        operation: AMDGPU_BO_LIST_OP_UPDATE,
        list_handle: 0,
        bo_number: 0,
        bo_info_size: 8,
        bo_info_ptr: 0,
    };
    assert_eq!(
        h.call_errno(nr::BO_LIST, bo_list_update.as_bytes(), &[]),
        Errno::ENOENT
    );
}
