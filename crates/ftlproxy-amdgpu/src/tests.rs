// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec;
use std::vec::Vec;

use ftlproxy_core::driver::{Condition, Driver, DriverState, GuestServices, Rewrite};
use ftlproxy_core::rewrite::{ClockId, Malformed, SystemMemory};
use ftlproxy_core::walk::{
    Backing, Binding, BoundObject, Completion, Dir, DriverQueueState, Feature, Field, Link, Name,
    Queue, RecordList, Residence, Rule, Signal, SignalSyncs, SubmittedWork, SyncArray, SyncUse,
    Visitor, VmRef, WaitSyncs, Walk,
};
use ftlproxy_core::{DrmName, EngineClass};
use ftlproxy_uapi::drm::{DRM_IOCTL_GEM_CLOSE, DRM_SYNCOBJ_WAIT_FLAGS_WAIT_FOR_SUBMIT};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_BO_LIST_OP_CREATE, AMDGPU_BO_LIST_OP_DESTROY, AMDGPU_BO_LIST_OP_UPDATE,
    AMDGPU_CHUNK_ID_BO_HANDLES, AMDGPU_CHUNK_ID_CP_GFX_SHADOW, AMDGPU_CHUNK_ID_DEPENDENCIES,
    AMDGPU_CHUNK_ID_FENCE, AMDGPU_CHUNK_ID_IB, AMDGPU_CHUNK_ID_SCHEDULED_DEPENDENCIES,
    AMDGPU_CHUNK_ID_SYNCOBJ_IN, AMDGPU_CHUNK_ID_SYNCOBJ_OUT,
    AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL, AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT,
    AMDGPU_CS_CHUNK_CP_GFX_SHADOW_FLAGS_INIT_SHADOW, AMDGPU_CTX_OP_ALLOC_CTX,
    AMDGPU_CTX_OP_FREE_CTX, AMDGPU_CTX_OP_GET_STABLE_PSTATE, AMDGPU_CTX_OP_QUERY_STATE,
    AMDGPU_CTX_OP_QUERY_STATE2, AMDGPU_CTX_OP_SET_STABLE_PSTATE, AMDGPU_CTX_PRIORITY_HIGH,
    AMDGPU_CTX_PRIORITY_LOW, AMDGPU_CTX_PRIORITY_NORMAL, AMDGPU_CTX_PRIORITY_UNSET,
    AMDGPU_CTX_PRIORITY_VERY_HIGH, AMDGPU_CTX_STABLE_PSTATE_PEAK, AMDGPU_GEM_CREATE_CPU_GTT_USWC,
    AMDGPU_GEM_CREATE_ENCRYPTED, AMDGPU_GEM_CREATE_NO_CPU_ACCESS,
    AMDGPU_GEM_CREATE_VM_ALWAYS_VALID, AMDGPU_GEM_DOMAIN_GTT, AMDGPU_GEM_DOMAIN_VRAM,
    AMDGPU_GEM_METADATA_OP_GET_METADATA, AMDGPU_GEM_METADATA_OP_SET_METADATA,
    AMDGPU_GEM_OP_GET_GEM_CREATE_INFO, AMDGPU_GEM_OP_SET_PLACEMENT, AMDGPU_HW_IP_COMPUTE,
    AMDGPU_HW_IP_DMA, AMDGPU_HW_IP_GFX, AMDGPU_HW_IP_NUM, AMDGPU_HW_IP_VCN_DEC, AMDGPU_HW_IP_VPE,
    AMDGPU_IB_FLAG_CE, AMDGPU_IB_FLAGS_SECURE, AMDGPU_INFO_ACCEL_WORKING, AMDGPU_INFO_DEV_INFO,
    AMDGPU_INFO_FW_GFX_ME, AMDGPU_INFO_FW_VERSION, AMDGPU_INFO_HW_IP_COUNT, AMDGPU_INFO_HW_IP_INFO,
    AMDGPU_INFO_MEMORY, AMDGPU_INFO_READ_MMR_REG, AMDGPU_INFO_SENSOR, AMDGPU_INFO_SENSOR_GPU_TEMP,
    AMDGPU_INFO_UQ_FW_AREAS, AMDGPU_INFO_VBIOS, AMDGPU_INFO_VBIOS_IMAGE, AMDGPU_INFO_VBIOS_INFO,
    AMDGPU_INFO_VBIOS_SIZE, AMDGPU_INFO_VIDEO_CAPS, AMDGPU_INFO_VIDEO_CAPS_DECODE,
    AMDGPU_INFO_VRAM_GTT, AMDGPU_VA_OP_CLEAR, AMDGPU_VA_OP_MAP, AMDGPU_VA_OP_REPLACE,
    AMDGPU_VA_OP_UNMAP, AMDGPU_VM_MTYPE_CC, AMDGPU_VM_OP_RESERVE_VMID, AMDGPU_VM_OP_UNRESERVE_VMID,
    AMDGPU_VM_PAGE_PRT, AMDGPU_VM_PAGE_READABLE, AMDGPU_VM_PAGE_WRITEABLE,
    DRM_IOCTL_AMDGPU_GEM_USERPTR, DrmAmdgpuBoList, DrmAmdgpuBoListIn, DrmAmdgpuCs,
    DrmAmdgpuCsChunk, DrmAmdgpuCsChunkCpGfxShadow, DrmAmdgpuCsChunkDep, DrmAmdgpuCsChunkFence,
    DrmAmdgpuCsChunkIb, DrmAmdgpuCsChunkSem, DrmAmdgpuCsChunkSyncobj, DrmAmdgpuCsIn, DrmAmdgpuCtx,
    DrmAmdgpuCtxIn, DrmAmdgpuGemCreate, DrmAmdgpuGemCreateIn, DrmAmdgpuGemCreateOut,
    DrmAmdgpuGemMetadata, DrmAmdgpuGemMmap, DrmAmdgpuGemMmapIn, DrmAmdgpuGemMmapOut,
    DrmAmdgpuGemOp, DrmAmdgpuGemVa, DrmAmdgpuGemWaitIdle, DrmAmdgpuGemWaitIdleIn,
    DrmAmdgpuHeapInfo, DrmAmdgpuInfo, DrmAmdgpuInfoVramGtt, DrmAmdgpuMemoryInfo, DrmAmdgpuVm,
    DrmAmdgpuVmIn, DrmAmdgpuWaitCs, DrmAmdgpuWaitCsIn, DrmAmdgpuWaitFences, DrmAmdgpuWaitFencesIn,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{ObjectId, QueueId};
use zerocopy::{FromBytes, FromZeros, IntoBytes};

use crate::cs::CsChunks;
use crate::{Amdgpu, DRIVER_NAME, Use, engine_class, info_query, nr};

#[derive(Default)]
struct Trace {
    returned_sizes: Vec<usize>,
    names: Vec<(u32, Name)>,
    uses: Vec<Use>,
    blobs: Vec<(u64, u32, Dir)>,
    arrays: Vec<(u64, u32, Dir)>,
    record_lists: Vec<(u64, u32, SubmittedWork)>,
    file_vm: bool,
    binds: Vec<(u32, Binding)>,
    placements: Vec<EngineClass>,
    syncobjs: Vec<(u32, Option<u64>, SyncUse)>,
    deadlines: Vec<u64>,
    queue: Option<Queue>,
}

#[derive(Debug, PartialEq, Eq)]
enum Stop {
    NonZero,
    Denied(Errno),
}

impl Visitor for Trace {
    type Error = Stop;

    fn returned<W: Walk>(&mut self, out: &mut W::Struct) -> Result<(), Stop> {
        self.returned_sizes.push(size_of::<W::Struct>());
        W::walk(out, self)
    }

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Stop> {
        Ok(())
    }

    fn deadline(&mut self, timeout_ns: &mut u64) -> Result<(), Stop> {
        self.deadlines.push(*timeout_ns);
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Stop> {
        field.is_zero().then_some(()).ok_or(Stop::NonZero)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Stop> {
        self.must_be_zero(field)
    }

    fn blob(&mut self, ptr: &mut u64, len: u32, dir: Dir) -> Result<(), Stop> {
        self.blobs.push((*ptr, len, dir));
        Ok(())
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, count: u32, dir: Dir) -> Result<(), Stop> {
        self.arrays.push((*ptr, count, dir));
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), Stop> {
        Ok(())
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Stop> {
        Ok(())
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Stop> {
        Ok(())
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Stop> {
        Ok(())
    }

    fn record_list<R: RecordList>(
        &mut self,
        ptr: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Stop> {
        self.record_lists.push((*ptr, *count, work));
        Ok(())
    }

    fn syncobj(
        &mut self,
        handle: &mut u32,
        point: Option<&mut u64>,
        sync_use: SyncUse,
    ) -> Result<(), Stop> {
        self.syncobjs
            .push((*handle, point.map(|value| *value), sync_use));
        Ok(())
    }

    fn file_vm(&mut self) -> Result<(), Stop> {
        self.file_vm = true;
        Ok(())
    }

    fn queue(&mut self, _: u32, _: Errno) -> Result<Option<Queue>, Stop> {
        Ok(self.queue)
    }

    fn placement(&mut self, class: EngineClass) -> Result<(), Stop> {
        self.placements.push(class);
        Ok(())
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Stop> {
        self.names.push((*field, name));
        Ok(())
    }

    fn binds(&mut self, object: BoundObject<'_>, binding: Binding) -> Result<(), Stop> {
        let handle = match object {
            BoundObject::Handle(handle) => *handle,
            BoundObject::Memory(id) => id.get(),
        };
        self.binds.push((handle, binding));
        Ok(())
    }

    fn uses<F: Feature>(&mut self, used: F) -> Result<(), Stop> {
        let used: &dyn Feature = &used;
        if let Some(used) = used.downcast::<Use>() {
            self.uses.push(*used);
        }
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Stop> {
        Err(Stop::Denied(rule.errno()))
    }
}

fn walk_ioctl(nr: u32, args: &mut [u8]) -> Result<Trace, Stop> {
    walk_ioctl_with(nr, args, Trace::default())
}

fn walk_ioctl_with(nr: u32, args: &mut [u8], mut trace: Trace) -> Result<Trace, Stop> {
    let ioctl = ftlproxy_core::walk::Registry::ioctl::<Trace>(&Amdgpu, nr).unwrap();
    ioctl.walk(args, &mut trace).map_err(|error| match error {
        ftlproxy_core::walk::WalkError::Length(_) | ftlproxy_core::walk::WalkError::Size { .. } => {
            panic!("size mismatch")
        }
        ftlproxy_core::walk::WalkError::Visitor(stop) => stop,
    })?;
    Ok(trace)
}

#[test]
fn registry_and_driver_metadata_match_amdgpu() {
    assert_eq!(Amdgpu::DRM_NAME, DRIVER_NAME);
    assert_eq!(DRIVER_NAME, "amdgpu");
    assert_eq!(
        ftlproxy_core::walk::Registry::file_vm(&Amdgpu),
        Some(Completion::Syncobj)
    );
    ftlproxy_uapi::assert_indexed_table(Amdgpu.commands());

    for forwarded in [
        nr::GEM_CREATE,
        nr::CTX,
        nr::BO_LIST,
        nr::CS,
        nr::INFO,
        nr::GEM_METADATA,
        nr::GEM_WAIT_IDLE,
        nr::GEM_VA,
        nr::WAIT_CS,
        nr::GEM_OP,
        nr::WAIT_FENCES,
        nr::VM,
    ] {
        assert!(
            Amdgpu.forwards(forwarded),
            "expected forward for {forwarded}"
        );
        assert!(ftlproxy_core::walk::Registry::ioctl::<Trace>(&Amdgpu, forwarded).is_some());
    }
    assert!(!Amdgpu.forwards(nr::GEM_MMAP));
    assert!(!Amdgpu.forwards(ioc_nr(DRM_IOCTL_GEM_CLOSE)));
    assert!(!Amdgpu.forwards(ioc_nr(DRM_IOCTL_AMDGPU_GEM_USERPTR)));
    assert!(
        ftlproxy_core::walk::Registry::ioctl::<Trace>(&Amdgpu, ioc_nr(DRM_IOCTL_GEM_CLOSE))
            .is_some()
    );
}

fn make_gem_create(bo_size: u64, domains: u64, domain_flags: u64) -> DrmAmdgpuGemCreate {
    let mut args = DrmAmdgpuGemCreate::default();
    let input: &mut DrmAmdgpuGemCreateIn = zerocopy::transmute_mut!(&mut args);
    *input = DrmAmdgpuGemCreateIn {
        bo_size,
        alignment: 4096,
        domains,
        domain_flags,
    };
    args
}

#[test]
fn gem_create_residence_and_vm_flags() {
    let mut shared_gtt = make_gem_create(4096, u64::from(AMDGPU_GEM_DOMAIN_GTT), 0);
    let trace = walk_ioctl(nr::GEM_CREATE, shared_gtt.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [8]);
    assert_eq!(
        trace.names,
        [(
            4096,
            Name::NewObject {
                size: 4096,
                residence: Residence::Host,
                vm: None,
                unknown: Errno::ENOENT,
                export_refused: None,
            }
        )]
    );
    assert_eq!(
        trace.uses,
        [Use::GemDomain(u64::from(AMDGPU_GEM_DOMAIN_GTT))]
    );

    let mut private_gtt = make_gem_create(
        8192,
        u64::from(AMDGPU_GEM_DOMAIN_GTT),
        u64::from(AMDGPU_GEM_CREATE_VM_ALWAYS_VALID),
    );
    let trace = walk_ioctl(nr::GEM_CREATE, private_gtt.as_mut_bytes()).unwrap();
    assert_eq!(
        trace.names[0].1,
        Name::NewObject {
            size: 8192,
            residence: Residence::Host,
            vm: Some(VmRef::OfFile),
            unknown: Errno::ENOENT,
            export_refused: Some(Errno::EPERM),
        }
    );
    assert_eq!(
        trace.uses,
        [
            Use::GemDomain(u64::from(AMDGPU_GEM_DOMAIN_GTT)),
            Use::GemCreateFlag(u64::from(AMDGPU_GEM_CREATE_VM_ALWAYS_VALID)),
        ]
    );
}

#[test]
fn gem_create_host_residence_and_refusals() {
    for (domains, flags) in [
        (u64::from(AMDGPU_GEM_DOMAIN_VRAM), 0),
        (u64::from(AMDGPU_GEM_DOMAIN_GTT | AMDGPU_GEM_DOMAIN_VRAM), 0),
        (
            u64::from(AMDGPU_GEM_DOMAIN_GTT),
            u64::from(AMDGPU_GEM_CREATE_CPU_GTT_USWC),
        ),
        (
            u64::from(AMDGPU_GEM_DOMAIN_GTT),
            u64::from(AMDGPU_GEM_CREATE_ENCRYPTED),
        ),
        (
            u64::from(AMDGPU_GEM_DOMAIN_GTT),
            u64::from(AMDGPU_GEM_CREATE_NO_CPU_ACCESS),
        ),
    ] {
        let mut host_bo = make_gem_create(4096, domains, flags);
        let trace = walk_ioctl(nr::GEM_CREATE, host_bo.as_mut_bytes()).unwrap();
        assert!(matches!(
            trace.names[0].1,
            Name::NewObject {
                residence: Residence::Host,
                ..
            }
        ));
    }

    let mut subpage_vram = make_gem_create(864, u64::from(AMDGPU_GEM_DOMAIN_VRAM), 0);
    let trace = walk_ioctl(nr::GEM_CREATE, subpage_vram.as_mut_bytes()).unwrap();
    assert_eq!(
        trace.names[0].1,
        Name::NewObject {
            size: 4096,
            residence: Residence::Host,
            vm: None,
            unknown: Errno::ENOENT,
            export_refused: None,
        }
    );

    assert_eq!(
        walk_ioctl(
            nr::GEM_CREATE,
            make_gem_create(u64::MAX, u64::from(AMDGPU_GEM_DOMAIN_VRAM), 0).as_mut_bytes()
        )
        .err(),
        Some(Stop::Denied(Errno::EINVAL))
    );

    assert_eq!(
        walk_ioctl(
            nr::GEM_CREATE,
            make_gem_create(0, u64::from(AMDGPU_GEM_DOMAIN_GTT), 0).as_mut_bytes()
        )
        .err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
    assert_eq!(
        walk_ioctl(nr::GEM_CREATE, make_gem_create(4096, 0, 0).as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
    assert_eq!(
        walk_ioctl(
            nr::GEM_CREATE,
            make_gem_create(4096, 1 << 7, 0).as_mut_bytes()
        )
        .err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
    assert_eq!(
        walk_ioctl(
            nr::GEM_CREATE,
            make_gem_create(4096, u64::from(AMDGPU_GEM_DOMAIN_GTT), 1 << 4).as_mut_bytes()
        )
        .err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
}

fn make_ctx(op: u32, flags: u32, ctx_id: u32, priority: i32) -> DrmAmdgpuCtx {
    let mut args = DrmAmdgpuCtx::default();
    let input: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut args);
    *input = DrmAmdgpuCtxIn {
        op,
        flags,
        ctx_id,
        priority,
    };
    args
}

#[test]
fn ctx_alloc_free_and_query_walks() {
    let mut alloc = make_ctx(
        AMDGPU_CTX_OP_ALLOC_CTX,
        0,
        0,
        AMDGPU_CTX_PRIORITY_NORMAL.cast_signed(),
    );
    let trace = walk_ioctl(nr::CTX, alloc.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [8]);
    assert_eq!(
        trace.names,
        [(
            AMDGPU_CTX_OP_ALLOC_CTX,
            Name::NewQueue {
                vm: VmRef::OfFile,
                unknown: Errno::ENOENT,
                state: DriverQueueState::new(0),
            }
        )]
    );
    assert_eq!(
        trace.uses,
        [
            Use::CtxOp(AMDGPU_CTX_OP_ALLOC_CTX),
            Use::CtxPriority(AMDGPU_CTX_PRIORITY_NORMAL.cast_signed()),
        ]
    );

    let mut alloc_unset = make_ctx(AMDGPU_CTX_OP_ALLOC_CTX, 0, 0, AMDGPU_CTX_PRIORITY_UNSET);
    let trace = walk_ioctl(nr::CTX, alloc_unset.as_mut_bytes()).unwrap();
    assert_eq!(trace.uses[1], Use::CtxPriority(AMDGPU_CTX_PRIORITY_UNSET));

    let mut alloc_high = make_ctx(
        AMDGPU_CTX_OP_ALLOC_CTX,
        0,
        0,
        AMDGPU_CTX_PRIORITY_HIGH.cast_signed(),
    );
    let trace = walk_ioctl(nr::CTX, alloc_high.as_mut_bytes()).unwrap();
    assert_eq!(
        trace.uses[1],
        Use::CtxPriority(AMDGPU_CTX_PRIORITY_HIGH.cast_signed())
    );

    let mut free = make_ctx(AMDGPU_CTX_OP_FREE_CTX, 0, 7, 0);
    let trace = walk_ioctl(nr::CTX, free.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [0usize; 0]);
    assert_eq!(
        trace.names,
        [(
            7,
            Name::ClosedQueue {
                unknown: Errno::EINVAL
            }
        )]
    );

    for op in [AMDGPU_CTX_OP_QUERY_STATE, AMDGPU_CTX_OP_QUERY_STATE2] {
        let mut query = make_ctx(op, 0, 9, 0);
        let trace = walk_ioctl(nr::CTX, query.as_mut_bytes()).unwrap();
        assert_eq!(trace.returned_sizes, [16]);
        assert_eq!(
            trace.names,
            [(
                9,
                Name::Queue {
                    unknown: Errno::EINVAL
                }
            )]
        );
    }
}

#[test]
fn ctx_pstate_and_refusals() {
    let mut get_pstate = make_ctx(AMDGPU_CTX_OP_GET_STABLE_PSTATE, 0, 4, 0);
    let trace = walk_ioctl(nr::CTX, get_pstate.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [8]);
    assert_eq!(
        trace.names,
        [(
            4,
            Name::Queue {
                unknown: Errno::EINVAL
            }
        )]
    );

    let mut set_pstate = make_ctx(
        AMDGPU_CTX_OP_SET_STABLE_PSTATE,
        AMDGPU_CTX_STABLE_PSTATE_PEAK,
        4,
        0,
    );
    let trace = walk_ioctl(nr::CTX, set_pstate.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [0usize; 0]);
    assert_eq!(
        trace.names,
        [(
            4,
            Name::Queue {
                unknown: Errno::EINVAL
            }
        )]
    );

    assert_eq!(
        walk_ioctl(nr::CTX, make_ctx(99, 0, 0, 0).as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
    assert_eq!(
        walk_ioctl(
            nr::CTX,
            make_ctx(AMDGPU_CTX_OP_ALLOC_CTX, 0, 0, 123).as_mut_bytes()
        )
        .err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
    assert_eq!(
        walk_ioctl(
            nr::CTX,
            make_ctx(AMDGPU_CTX_OP_ALLOC_CTX, 1, 0, 0).as_mut_bytes()
        )
        .err(),
        Some(Stop::NonZero)
    );
    assert_eq!(
        walk_ioctl(
            nr::CTX,
            make_ctx(AMDGPU_CTX_OP_SET_STABLE_PSTATE, 99, 4, 0).as_mut_bytes()
        )
        .err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
}

#[test]
fn bo_list_walks_create_update_destroy_and_rejects_bad_sizes() {
    let make = |operation, list_handle, bo_number, bo_info_size, bo_info_ptr| {
        let mut args = DrmAmdgpuBoList::default();
        let input: &mut DrmAmdgpuBoListIn = zerocopy::transmute_mut!(&mut args);
        *input = DrmAmdgpuBoListIn {
            operation,
            list_handle,
            bo_number,
            bo_info_size,
            bo_info_ptr,
        };
        args
    };

    let mut create = make(AMDGPU_BO_LIST_OP_CREATE, 0, 3, 8, 0x2000);
    let trace = walk_ioctl(nr::BO_LIST, create.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [8]);
    assert_eq!(trace.arrays, [(0x2000, 3, Dir::In)]);

    let mut update = make(AMDGPU_BO_LIST_OP_UPDATE, 5, 2, 8, 0x3000);
    let trace = walk_ioctl(nr::BO_LIST, update.as_mut_bytes()).unwrap();
    assert_eq!(trace.arrays, [(0x3000, 2, Dir::In)]);

    let mut destroy = make(AMDGPU_BO_LIST_OP_DESTROY, 5, 0, 0, 0);
    let trace = walk_ioctl(nr::BO_LIST, destroy.as_mut_bytes()).unwrap();
    assert_eq!(trace.arrays, [] as [(u64, u32, Dir); 0]);

    assert_eq!(
        walk_ioctl(
            nr::BO_LIST,
            make(AMDGPU_BO_LIST_OP_CREATE, 0, 1, 16, 0x2000).as_mut_bytes()
        )
        .err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
    assert_eq!(
        walk_ioctl(
            nr::BO_LIST,
            make(AMDGPU_BO_LIST_OP_UPDATE, 0, 1, 8, 0x3000).as_mut_bytes()
        )
        .err(),
        Some(Stop::Denied(Errno::ENOENT))
    );
    assert_eq!(
        walk_ioctl(
            nr::BO_LIST,
            make(AMDGPU_BO_LIST_OP_DESTROY, 0, 0, 0, 0).as_mut_bytes()
        )
        .err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
    assert_eq!(
        walk_ioctl(
            nr::BO_LIST,
            make(AMDGPU_BO_LIST_OP_DESTROY, 5, 1, 0, 0).as_mut_bytes()
        )
        .err(),
        Some(Stop::NonZero)
    );
}

#[test]
fn cs_and_chunk_headers_walk_every_chunk_type() {
    let mut args = DrmAmdgpuCs::default();
    let input: &mut DrmAmdgpuCsIn = zerocopy::transmute_mut!(&mut args);
    *input = DrmAmdgpuCsIn {
        ctx_id: 11,
        bo_list_handle: 2,
        num_chunks: 3,
        flags: 0,
        chunks: 0x4000,
    };
    let trace = walk_ioctl_with(
        nr::CS,
        args.as_mut_bytes(),
        Trace {
            queue: Some(Queue {
                state: DriverQueueState::new(0),
                completion: Completion::Syncobj,
            }),
            ..Trace::default()
        },
    )
    .unwrap();
    assert_eq!(trace.returned_sizes, [8]);
    assert_eq!(
        trace.names,
        [(
            11,
            Name::Queue {
                unknown: Errno::EINVAL
            }
        )]
    );
    assert_eq!(
        trace.record_lists,
        [(
            0x4000,
            3,
            SubmittedWork::Exec {
                queue: 11,
                completion: Some(Completion::Syncobj),
                writes_user_fences: Some(false),
            }
        )]
    );

    let work = SubmittedWork::Exec {
        queue: 11,
        completion: Some(Completion::Syncobj),
        writes_user_fences: Some(false),
    };
    for (chunk_id, dw, is_sync, expected_count) in [
        (AMDGPU_CHUNK_ID_IB, 8, false, 1),
        (AMDGPU_CHUNK_ID_BO_HANDLES, 6, false, 1),
        (AMDGPU_CHUNK_ID_DEPENDENCIES, 12, false, 2),
        (AMDGPU_CHUNK_ID_SCHEDULED_DEPENDENCIES, 6, false, 1),
        (AMDGPU_CHUNK_ID_FENCE, 2, false, 1),
        (AMDGPU_CHUNK_ID_CP_GFX_SHADOW, 8, false, 1),
        (AMDGPU_CHUNK_ID_SYNCOBJ_IN, 3, true, 3),
        (AMDGPU_CHUNK_ID_SYNCOBJ_OUT, 2, true, 2),
        (AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT, 8, true, 2),
        (AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL, 4, true, 1),
    ] {
        let mut chunk = DrmAmdgpuCsChunk {
            chunk_id,
            length_dw: dw,
            chunk_data: 0x9000,
        };
        assert_eq!(CsChunks::is_sync(&chunk), is_sync);
        let mut trace = Trace::default();
        CsChunks::walk_record(&mut chunk, &mut trace, work).unwrap();
        assert_eq!(trace.uses, [Use::CsChunk(chunk_id)]);
        assert_eq!(trace.arrays, [(0x9000, expected_count, Dir::In)]);
    }
}

#[test]
fn cs_chunks_reject_bad_lengths_and_synthesize_timeline_syncs() {
    let work = SubmittedWork::Exec {
        queue: 11,
        completion: Some(Completion::Syncobj),
        writes_user_fences: Some(false),
    };
    for bad in [
        DrmAmdgpuCsChunk {
            chunk_id: 99,
            length_dw: 4,
            chunk_data: 0x9000,
        },
        DrmAmdgpuCsChunk {
            chunk_id: AMDGPU_CHUNK_ID_IB,
            length_dw: 0,
            chunk_data: 0x9000,
        },
        DrmAmdgpuCsChunk {
            chunk_id: AMDGPU_CHUNK_ID_IB,
            length_dw: 4,
            chunk_data: 0x9000,
        },
        DrmAmdgpuCsChunk {
            chunk_id: AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT,
            length_dw: 5,
            chunk_data: 0x9000,
        },
        DrmAmdgpuCsChunk {
            chunk_id: AMDGPU_CHUNK_ID_SYNCOBJ_IN,
            length_dw: u32::MAX,
            chunk_data: 0x9000,
        },
    ] {
        let mut bad = bad;
        let mut trace = Trace::default();
        assert_eq!(
            CsChunks::walk_record(&mut bad, &mut trace, work),
            Err(Stop::Denied(Errno::EINVAL))
        );
    }

    let wait_rec = CsChunks::wait_record(2);
    assert_eq!(wait_rec.chunk_id, AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT);
    assert_eq!(wait_rec.length_dw, 8);
    let wait_entry = CsChunks::wait_entry(15, 42);
    assert_eq!(
        (wait_entry.handle, wait_entry.flags, wait_entry.point),
        (15, 0, 42)
    );

    let (sig_rec, sig_entry) = CsChunks::signal_record(Signal::Timeline {
        handle: 7,
        point: 99,
    });
    assert_eq!(sig_rec.chunk_id, AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL);
    assert_eq!(sig_rec.length_dw, 4);
    assert_eq!(
        (sig_entry.handle, sig_entry.flags, sig_entry.point),
        (7, 0, 99)
    );
}

struct InlineTrace<'a> {
    inner: Trace,
    payload: &'a mut [u8],
}

impl Visitor for InlineTrace<'_> {
    type Error = Stop;

    fn scalar<T: Field>(&mut self, f: &mut T) -> Result<(), Stop> {
        self.inner.scalar(f)
    }
    fn must_be_zero<T: Field>(&mut self, f: &T) -> Result<(), Stop> {
        self.inner.must_be_zero(f)
    }
    fn reserved<T: Field>(&mut self, f: &T) -> Result<(), Stop> {
        self.inner.reserved(f)
    }
    fn blob(&mut self, p: &mut u64, l: u32, d: Dir) -> Result<(), Stop> {
        self.inner.blob(p, l, d)
    }
    fn array<W: Walk>(&mut self, _: &mut u64, count: u32, _: Dir) -> Result<(), Stop> {
        assert_eq!(self.payload.len(), count as usize * size_of::<W::Struct>());
        for slot in self.payload.chunks_exact_mut(size_of::<W::Struct>()) {
            let mut item = W::Struct::read_from_bytes(slot).unwrap();
            W::walk(&mut item, &mut self.inner)?;
        }
        Ok(())
    }
    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), Stop> {
        Ok(())
    }
    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Stop> {
        Ok(())
    }
    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Stop> {
        Ok(())
    }
    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Stop> {
        Ok(())
    }
    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Stop> {
        Ok(())
    }
    fn uses<F: Feature>(&mut self, used: F) -> Result<(), Stop> {
        self.inner.uses(used)
    }
    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Stop> {
        self.inner.deny(rule)
    }
}

fn walk_chunk_payload(chunk_id: u32, payload: &mut [u8]) -> Result<Trace, Stop> {
    let mut chunk = DrmAmdgpuCsChunk {
        chunk_id,
        length_dw: u32::try_from(payload.len() / 4).unwrap(),
        chunk_data: 0,
    };
    let mut trace = InlineTrace {
        inner: Trace::default(),
        payload,
    };
    CsChunks::walk_record(
        &mut chunk,
        &mut trace,
        SubmittedWork::Exec {
            queue: 1,
            completion: Some(Completion::Syncobj),
            writes_user_fences: Some(false),
        },
    )?;
    Ok(trace.inner)
}

#[test]
fn cs_ib_and_shadow_payloads_validate_fields_and_placements() {
    let mut ib = DrmAmdgpuCsChunkIb {
        pad: 0,
        flags: AMDGPU_IB_FLAG_CE | AMDGPU_IB_FLAGS_SECURE,
        va_start: 0x10_0000,
        ib_bytes: 256,
        ip_type: AMDGPU_HW_IP_COMPUTE,
        ip_instance: 0,
        ring: 0,
    };
    let trace = walk_chunk_payload(AMDGPU_CHUNK_ID_IB, ib.as_mut_bytes()).unwrap();
    assert_eq!(trace.placements, [EngineClass::Compute]);
    assert_eq!(
        trace.uses,
        [
            Use::CsChunk(AMDGPU_CHUNK_ID_IB),
            Use::IbFlag(AMDGPU_IB_FLAG_CE),
            Use::IbFlag(AMDGPU_IB_FLAGS_SECURE),
        ]
    );

    let mut bad_ip = DrmAmdgpuCsChunkIb {
        ip_type: AMDGPU_HW_IP_NUM,
        ..ib
    };
    assert_eq!(
        walk_chunk_payload(AMDGPU_CHUNK_ID_IB, bad_ip.as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::EINVAL))
    );

    let mut shadow = DrmAmdgpuCsChunkCpGfxShadow {
        shadow_va: 0x1000,
        csa_va: 0x2000,
        gds_va: 0,
        flags: u64::from(AMDGPU_CS_CHUNK_CP_GFX_SHADOW_FLAGS_INIT_SHADOW),
    };
    assert!(walk_chunk_payload(AMDGPU_CHUNK_ID_CP_GFX_SHADOW, shadow.as_mut_bytes()).is_ok());
    assert_eq!(engine_class(AMDGPU_HW_IP_GFX), EngineClass::Render);
    assert_eq!(engine_class(AMDGPU_HW_IP_DMA), EngineClass::Copy);
    assert_eq!(engine_class(AMDGPU_HW_IP_VCN_DEC), EngineClass::VideoDecode);
    assert_eq!(engine_class(AMDGPU_HW_IP_VPE), EngineClass::VideoEnhance);
}

#[test]
fn cs_sync_dependency_and_fence_payloads_walk_names_and_syncobjs() {
    let mut syncobj = DrmAmdgpuCsChunkSyncobj {
        handle: 5,
        flags: DRM_SYNCOBJ_WAIT_FLAGS_WAIT_FOR_SUBMIT,
        point: 12,
    };
    let trace = walk_chunk_payload(
        AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT,
        syncobj.as_mut_bytes(),
    )
    .unwrap();
    assert_eq!(trace.syncobjs, [(5, Some(12), SyncUse::Wait)]);

    let mut sig_syncobj = DrmAmdgpuCsChunkSyncobj {
        handle: 6,
        flags: DRM_SYNCOBJ_WAIT_FLAGS_WAIT_FOR_SUBMIT,
        point: 13,
    };
    let trace = walk_chunk_payload(
        AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL,
        sig_syncobj.as_mut_bytes(),
    )
    .unwrap();
    assert_eq!(trace.syncobjs, [(6, Some(13), SyncUse::Signal)]);

    let mut bo_handles = DrmAmdgpuBoListIn {
        operation: u32::MAX,
        list_handle: u32::MAX,
        bo_number: 2,
        bo_info_size: 8,
        bo_info_ptr: 0x7000,
    };
    let trace = walk_chunk_payload(AMDGPU_CHUNK_ID_BO_HANDLES, bo_handles.as_mut_bytes()).unwrap();
    assert_eq!(trace.arrays, [(0x7000, 2, Dir::In)]);

    let mut dep = DrmAmdgpuCsChunkDep {
        ip_type: AMDGPU_HW_IP_GFX,
        ip_instance: 0,
        ring: 0,
        ctx_id: 22,
        handle: 99,
    };
    let trace = walk_chunk_payload(AMDGPU_CHUNK_ID_DEPENDENCIES, dep.as_mut_bytes()).unwrap();
    assert_eq!(
        trace.names,
        [(
            22,
            Name::Queue {
                unknown: Errno::EINVAL
            }
        )]
    );

    let mut fence = DrmAmdgpuCsChunkFence {
        handle: 33,
        offset: 8,
    };
    let trace = walk_chunk_payload(AMDGPU_CHUNK_ID_FENCE, fence.as_mut_bytes()).unwrap();
    assert_eq!(trace.names, [(33, Name::Object)]);

    let mut sem = DrmAmdgpuCsChunkSem { handle: 77 };
    let trace = walk_chunk_payload(AMDGPU_CHUNK_ID_SYNCOBJ_OUT, sem.as_mut_bytes()).unwrap();
    assert_eq!(trace.syncobjs, [(77, None, SyncUse::Signal)]);
}

#[test]
fn info_walks_queries_and_caps_return_size() {
    let mut info = DrmAmdgpuInfo {
        return_pointer: 0x5000,
        return_size: 96,
        query: AMDGPU_INFO_MEMORY,
        ..Default::default()
    };
    assert_eq!(
        ftlproxy_core::walk::Registry::operation(&Amdgpu, nr::INFO, info.as_bytes()),
        Some(info_query(AMDGPU_INFO_MEMORY))
    );
    let trace = walk_ioctl(nr::INFO, info.as_mut_bytes()).unwrap();
    assert_eq!(trace.uses, [Use::InfoQuery(AMDGPU_INFO_MEMORY)]);
    assert_eq!(trace.blobs, [(0x5000, 96, Dir::Out)]);

    let mut mmr = DrmAmdgpuInfo {
        return_pointer: 0x6000,
        return_size: 16,
        query: AMDGPU_INFO_READ_MMR_REG,
        ..Default::default()
    };
    mmr.anon_1.bindgen_union_field = [0x100, 4, 0, 0];
    let trace = walk_ioctl(nr::INFO, mmr.as_mut_bytes()).unwrap();
    assert_eq!(trace.blobs, [(0x6000, 16, Dir::Out)]);

    mmr.return_size = 20;
    assert_eq!(
        walk_ioctl(nr::INFO, mmr.as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::EINVAL))
    );

    for (query, words, size) in [
        (AMDGPU_INFO_ACCEL_WORKING, [0; 4], 4),
        (AMDGPU_INFO_DEV_INFO, [0; 4], 440),
        (AMDGPU_INFO_HW_IP_INFO, [AMDGPU_HW_IP_GFX, 0, 0, 0], 40),
        (AMDGPU_INFO_HW_IP_COUNT, [AMDGPU_HW_IP_COMPUTE, 0, 0, 0], 4),
        (AMDGPU_INFO_FW_VERSION, [AMDGPU_INFO_FW_GFX_ME, 0, 0, 0], 8),
        (AMDGPU_INFO_VBIOS, [AMDGPU_INFO_VBIOS_SIZE, 0, 0, 0], 4),
        (AMDGPU_INFO_VBIOS, [AMDGPU_INFO_VBIOS_IMAGE, 0, 0, 0], 65536),
        (AMDGPU_INFO_VBIOS, [AMDGPU_INFO_VBIOS_INFO, 0, 0, 0], 200),
        (
            AMDGPU_INFO_SENSOR,
            [AMDGPU_INFO_SENSOR_GPU_TEMP, 0, 0, 0],
            4,
        ),
        (
            AMDGPU_INFO_VIDEO_CAPS,
            [AMDGPU_INFO_VIDEO_CAPS_DECODE, 0, 0, 0],
            192,
        ),
    ] {
        let mut q = DrmAmdgpuInfo {
            return_pointer: 0x7000,
            return_size: size,
            query,
            ..Default::default()
        };
        q.anon_1.bindgen_union_field = words;
        let trace = walk_ioctl(nr::INFO, q.as_mut_bytes()).unwrap();
        assert_eq!(trace.blobs, [(0x7000, size, Dir::Out)]);
    }

    let mut padded_dev_info = DrmAmdgpuInfo {
        return_pointer: 0x7000,
        return_size: 448,
        query: AMDGPU_INFO_DEV_INFO,
        ..Default::default()
    };
    let trace = walk_ioctl(nr::INFO, padded_dev_info.as_mut_bytes()).unwrap();
    assert_eq!(padded_dev_info.return_size, 440);
    assert_eq!(trace.blobs, [(0x7000, 440, Dir::Out)]);

    let mut bad_query = DrmAmdgpuInfo {
        query: 0x99,
        ..Default::default()
    };
    assert_eq!(
        walk_ioctl(nr::INFO, bad_query.as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::EINVAL))
    );

    let mut non_zero_tail = DrmAmdgpuInfo {
        return_pointer: 0x5000,
        return_size: 4,
        query: AMDGPU_INFO_ACCEL_WORKING,
        ..Default::default()
    };
    non_zero_tail.anon_1.bindgen_union_field[0] = 1;
    assert_eq!(
        walk_ioctl(nr::INFO, non_zero_tail.as_mut_bytes()).err(),
        Some(Stop::NonZero)
    );
}

#[test]
fn info_uq_fw_areas_checks_ip_type_before_reporting_use() {
    let mut uq_gfx = DrmAmdgpuInfo {
        return_pointer: 0x5000,
        return_size: 16,
        query: AMDGPU_INFO_UQ_FW_AREAS,
        ..Default::default()
    };
    uq_gfx.anon_1.bindgen_union_field = [AMDGPU_HW_IP_GFX, 0, 0, 0];
    let trace = walk_ioctl(nr::INFO, uq_gfx.as_mut_bytes()).unwrap();
    assert_eq!(trace.uses, [Use::InfoQuery(AMDGPU_INFO_UQ_FW_AREAS)]);

    let mut uq_vcn = DrmAmdgpuInfo {
        return_pointer: 0x5000,
        return_size: 16,
        query: AMDGPU_INFO_UQ_FW_AREAS,
        ..Default::default()
    };
    uq_vcn.anon_1.bindgen_union_field = [AMDGPU_HW_IP_VCN_DEC, 0, 0, 0];
    let mut trace = Trace::default();
    let ioctl = ftlproxy_core::walk::Registry::ioctl::<Trace>(&Amdgpu, nr::INFO).unwrap();
    assert!(matches!(
        ioctl.walk(uq_vcn.as_mut_bytes(), &mut trace),
        Err(ftlproxy_core::walk::WalkError::Visitor(Stop::Denied(
            Errno::EINVAL
        )))
    ));
    assert_eq!(trace.uses, [] as [Use; 0]);
}

#[test]
fn gem_va_walks_map_replace_prt_clear_and_unmap() {
    let mut map = DrmAmdgpuGemVa {
        handle: 7,
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE | AMDGPU_VM_MTYPE_CC,
        va_address: 0x10_0000,
        offset_in_bo: 0x1000,
        map_size: 0x4000,
        ..Default::default()
    };
    let trace = walk_ioctl(nr::GEM_VA, map.as_mut_bytes()).unwrap();
    assert!(trace.file_vm);
    assert_eq!(
        trace.binds,
        [(
            7,
            Binding::Map {
                addr: 0x10_0000,
                range: 0x4000,
                backing: Backing::Object { offset: 0x1000 },
                writable: true,
            }
        )]
    );
    assert_eq!(
        trace.uses,
        [
            Use::VaOp(AMDGPU_VA_OP_MAP),
            Use::VaFlag(AMDGPU_VM_PAGE_READABLE),
            Use::VaFlag(AMDGPU_VM_PAGE_WRITEABLE),
            Use::VaFlag(AMDGPU_VM_MTYPE_CC),
        ]
    );

    let mut prt = DrmAmdgpuGemVa {
        handle: 0,
        operation: AMDGPU_VA_OP_REPLACE,
        flags: AMDGPU_VM_PAGE_PRT,
        va_address: 0x20_0000,
        map_size: 0x2000,
        ..Default::default()
    };
    let trace = walk_ioctl(nr::GEM_VA, prt.as_mut_bytes()).unwrap();
    assert_eq!(
        trace.binds,
        [(
            0,
            Binding::Map {
                addr: 0x20_0000,
                range: 0x2000,
                backing: Backing::Null,
                writable: false,
            }
        )]
    );

    let mut clear = DrmAmdgpuGemVa {
        handle: 0,
        operation: AMDGPU_VA_OP_CLEAR,
        va_address: 0x10_0000,
        map_size: 0x4000,
        ..Default::default()
    };
    let trace = walk_ioctl(nr::GEM_VA, clear.as_mut_bytes()).unwrap();
    assert_eq!(
        trace.binds,
        [(
            0,
            Binding::Unmap {
                addr: 0x10_0000,
                range: 0x4000,
            }
        )]
    );

    let mut unmap = DrmAmdgpuGemVa {
        handle: 7,
        operation: AMDGPU_VA_OP_UNMAP,
        va_address: 0x10_0000,
        map_size: 0x4000,
        ..Default::default()
    };
    let trace = walk_ioctl(nr::GEM_VA, unmap.as_mut_bytes()).unwrap();
    assert_eq!(
        trace.binds,
        [(
            7,
            Binding::Unmap {
                addr: 0x10_0000,
                range: 0x4000,
            }
        )]
    );
}

#[test]
fn gem_va_refuses_invalid_handles_flags_and_syncobjs() {
    let map = DrmAmdgpuGemVa {
        handle: 7,
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE | AMDGPU_VM_MTYPE_CC,
        va_address: 0x10_0000,
        offset_in_bo: 0x1000,
        map_size: 0x4000,
        ..Default::default()
    };
    let mut prt_with_handle = DrmAmdgpuGemVa {
        handle: 5,
        operation: AMDGPU_VA_OP_REPLACE,
        flags: AMDGPU_VM_PAGE_PRT,
        va_address: 0x20_0000,
        map_size: 0x2000,
        ..Default::default()
    };
    assert_eq!(
        walk_ioctl(nr::GEM_VA, prt_with_handle.as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
    let mut map_no_handle = DrmAmdgpuGemVa { handle: 0, ..map };
    assert_eq!(
        walk_ioctl(nr::GEM_VA, map_no_handle.as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::ENOENT))
    );
    let mut unmap_no_handle = DrmAmdgpuGemVa {
        handle: 0,
        operation: AMDGPU_VA_OP_UNMAP,
        flags: 0,
        ..map
    };
    assert_eq!(
        walk_ioctl(nr::GEM_VA, unmap_no_handle.as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::ENOENT))
    );
    let mut unmap_prt = DrmAmdgpuGemVa {
        handle: 0,
        operation: AMDGPU_VA_OP_UNMAP,
        flags: AMDGPU_VM_PAGE_PRT,
        ..map
    };
    assert!(walk_ioctl(nr::GEM_VA, unmap_prt.as_mut_bytes()).is_ok());
    let mut bad_mtype = DrmAmdgpuGemVa {
        flags: 7 << 5,
        ..map
    };
    assert_eq!(
        walk_ioctl(nr::GEM_VA, bad_mtype.as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::EINVAL))
    );
    let mut syncobj_out = DrmAmdgpuGemVa {
        vm_timeline_syncobj_out: 1,
        ..map
    };
    assert_eq!(
        walk_ioctl(nr::GEM_VA, syncobj_out.as_mut_bytes()).err(),
        Some(Stop::NonZero)
    );
}

#[test]
fn metadata_wait_idle_wait_cs_gem_op_wait_fences_and_vm_walks() {
    let mut meta = DrmAmdgpuGemMetadata::new_zeroed();
    meta.handle = 3;
    meta.op = AMDGPU_GEM_METADATA_OP_SET_METADATA;
    meta.data.data_size_bytes = 64;
    let trace = walk_ioctl(nr::GEM_METADATA, meta.as_mut_bytes()).unwrap();
    assert_eq!(trace.names, [(3, Name::Object)]);
    meta.data.flags = 0x1234;
    assert_eq!(
        walk_ioctl(nr::GEM_METADATA, meta.as_mut_bytes()).err(),
        Some(Stop::NonZero)
    );
    meta.op = AMDGPU_GEM_METADATA_OP_GET_METADATA;
    assert!(walk_ioctl(nr::GEM_METADATA, meta.as_mut_bytes()).is_ok());
    meta.data.data_size_bytes = 260;
    assert_eq!(
        walk_ioctl(nr::GEM_METADATA, meta.as_mut_bytes()).err(),
        Some(Stop::Denied(Errno::EINVAL))
    );

    let mut wait_idle = DrmAmdgpuGemWaitIdle::default();
    let input: &mut DrmAmdgpuGemWaitIdleIn = zerocopy::transmute_mut!(&mut wait_idle);
    *input = DrmAmdgpuGemWaitIdleIn {
        handle: 4,
        flags: 0,
        timeout: 1000,
    };
    let trace = walk_ioctl(nr::GEM_WAIT_IDLE, wait_idle.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [8]);
    assert_eq!(trace.names, [(4, Name::Object)]);
    assert_eq!(trace.deadlines, [1000]);

    let mut wait_cs = DrmAmdgpuWaitCs::default();
    let input: &mut DrmAmdgpuWaitCsIn = zerocopy::transmute_mut!(&mut wait_cs);
    *input = DrmAmdgpuWaitCsIn {
        handle: 12,
        timeout: 500,
        ip_type: AMDGPU_HW_IP_GFX,
        ip_instance: 0,
        ring: 0,
        ctx_id: 9,
    };
    let trace = walk_ioctl(nr::WAIT_CS, wait_cs.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [8]);
    let ctx_queue = Name::Queue {
        unknown: Errno::EINVAL,
    };
    assert_eq!(trace.names, [(9, ctx_queue)]);
    assert_eq!(trace.deadlines, [500]);

    let mut gem_op = DrmAmdgpuGemOp {
        handle: 5,
        op: AMDGPU_GEM_OP_GET_GEM_CREATE_INFO,
        value: 0x8000,
        num_entries: 0,
        padding: 0,
    };
    let trace = walk_ioctl(nr::GEM_OP, gem_op.as_mut_bytes()).unwrap();
    assert_eq!(trace.names, [(5, Name::Object)]);
    assert_eq!(trace.blobs, [(0x8000, 32, Dir::Out)]);
    assert_eq!(trace.uses, [Use::GemOp(AMDGPU_GEM_OP_GET_GEM_CREATE_INFO)]);

    let mut set_placement = DrmAmdgpuGemOp {
        handle: 5,
        op: AMDGPU_GEM_OP_SET_PLACEMENT,
        value: u64::from(AMDGPU_GEM_DOMAIN_VRAM),
        num_entries: 0,
        padding: 0,
    };
    let trace = walk_ioctl(nr::GEM_OP, set_placement.as_mut_bytes()).unwrap();
    assert_eq!(
        trace.uses,
        [
            Use::GemOp(AMDGPU_GEM_OP_SET_PLACEMENT),
            Use::GemDomain(u64::from(AMDGPU_GEM_DOMAIN_VRAM)),
        ]
    );

    let mut wait_fences = DrmAmdgpuWaitFences::default();
    let input: &mut DrmAmdgpuWaitFencesIn = zerocopy::transmute_mut!(&mut wait_fences);
    *input = DrmAmdgpuWaitFencesIn {
        fences: 0xa000,
        fence_count: 2,
        wait_all: 1,
        timeout_ns: 100,
    };
    let trace = walk_ioctl(nr::WAIT_FENCES, wait_fences.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [8]);
    assert_eq!(trace.arrays, [(0xa000, 2, Dir::In)]);
    assert_eq!(trace.deadlines, [100]);

    let mut vm = DrmAmdgpuVm::default();
    let input: &mut DrmAmdgpuVmIn = zerocopy::transmute_mut!(&mut vm);
    *input = DrmAmdgpuVmIn {
        op: AMDGPU_VM_OP_RESERVE_VMID,
        flags: 0,
    };
    let trace = walk_ioctl(nr::VM, vm.as_mut_bytes()).unwrap();
    assert_eq!(trace.returned_sizes, [8]);
    assert_eq!(trace.uses, [Use::VmOp(AMDGPU_VM_OP_RESERVE_VMID)]);

    let mut vm_unreserve = DrmAmdgpuVm::default();
    let input: &mut DrmAmdgpuVmIn = zerocopy::transmute_mut!(&mut vm_unreserve);
    *input = DrmAmdgpuVmIn {
        op: AMDGPU_VM_OP_UNRESERVE_VMID,
        flags: 0,
    };
    assert!(walk_ioctl(nr::VM, vm_unreserve.as_mut_bytes()).is_ok());
}

#[test]
fn guest_rewrites_clamp_gtt_for_full_and_prefix_buffers() {
    let system = SystemMemory {
        total: 4 << 30,
        used: 1 << 30,
    };
    let Rewrite::SystemMemory(rewrite_mem) =
        Amdgpu.rewrite(info_query(AMDGPU_INFO_MEMORY)).unwrap()
    else {
        panic!("expected SystemMemory rewrite");
    };
    let mut mem = DrmAmdgpuMemoryInfo {
        vram: DrmAmdgpuHeapInfo {
            total_heap_size: 16 << 30,
            usable_heap_size: 15 << 30,
            heap_usage: 2 << 30,
            max_allocation: 12 << 30,
        },
        cpu_accessible_vram: DrmAmdgpuHeapInfo {
            total_heap_size: 16 << 30,
            usable_heap_size: 15 << 30,
            heap_usage: 1 << 30,
            max_allocation: 12 << 30,
        },
        gtt: DrmAmdgpuHeapInfo {
            total_heap_size: 32 << 30,
            usable_heap_size: 30 << 30,
            heap_usage: 6 << 30,
            max_allocation: 24 << 30,
        },
    };
    rewrite_mem(mem.as_mut_bytes(), system).unwrap();
    assert_eq!(mem.vram.total_heap_size, 16 << 30);
    assert_eq!(mem.cpu_accessible_vram.total_heap_size, 16 << 30);
    assert_eq!(mem.gtt.total_heap_size, 4 << 30);
    assert_eq!(mem.gtt.usable_heap_size, 4 << 30);
    assert_eq!(mem.gtt.heap_usage, 4 << 30);
    assert_eq!(mem.gtt.max_allocation, 4 << 30);

    let mut short_prefix = vec![0u8; 72];
    short_prefix[64..72].copy_from_slice(&(32u64 << 30).to_ne_bytes());
    rewrite_mem(&mut short_prefix, system).unwrap();
    assert_eq!(
        u64::read_from_bytes(&short_prefix[64..72]).unwrap(),
        4 << 30
    );

    let mut too_long = vec![0u8; size_of::<DrmAmdgpuMemoryInfo>() + 1];
    assert_eq!(rewrite_mem(&mut too_long, system), Err(Malformed));

    let Rewrite::SystemMemory(rewrite_vram_gtt) =
        Amdgpu.rewrite(info_query(AMDGPU_INFO_VRAM_GTT)).unwrap()
    else {
        panic!("expected SystemMemory rewrite");
    };
    let mut vg = DrmAmdgpuInfoVramGtt {
        vram_size: 16 << 30,
        vram_cpu_accessible_size: 16 << 30,
        gtt_size: 32 << 30,
    };
    rewrite_vram_gtt(vg.as_mut_bytes(), system).unwrap();
    assert_eq!(vg.vram_size, 16 << 30);
    assert_eq!(vg.gtt_size, 4 << 30);

    let mut short_vg = vec![0u8; 16];
    rewrite_vram_gtt(&mut short_vg, system).unwrap();
    assert!(Amdgpu.rewrite(info_query(AMDGPU_INFO_DEV_INFO)).is_none());
}

struct FakeGuest {
    offset: u64,
    seen_handle: Option<u32>,
}

impl GuestServices for FakeGuest {
    fn mmap_offset(&mut self, handle: u32) -> Result<u64, Errno> {
        self.seen_handle = Some(handle);
        Ok(self.offset)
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

#[test]
fn local_gem_mmap_and_create_memory_object_work() {
    let mut guest = FakeGuest {
        offset: 0x1_0000_0000,
        seen_handle: None,
    };
    let mut args = DrmAmdgpuGemMmap::default();
    let input: &mut DrmAmdgpuGemMmapIn = zerocopy::transmute_mut!(&mut args);
    *input = DrmAmdgpuGemMmapIn { handle: 17, pad: 0 };
    assert_eq!(
        Amdgpu.local(nr::GEM_MMAP, args.as_mut_bytes(), &mut guest),
        Some(Ok(()))
    );
    assert_eq!(guest.seen_handle, Some(17));
    let out: &DrmAmdgpuGemMmapOut = zerocopy::transmute_ref!(&args);
    assert_eq!(out.addr_ptr, 0x1_0000_0000);

    let mut bad_pad = DrmAmdgpuGemMmap::default();
    let input: &mut DrmAmdgpuGemMmapIn = zerocopy::transmute_mut!(&mut bad_pad);
    *input = DrmAmdgpuGemMmapIn { handle: 17, pad: 1 };
    assert_eq!(
        Amdgpu.local(nr::GEM_MMAP, bad_pad.as_mut_bytes(), &mut guest),
        Some(Err(Errno::EINVAL))
    );
    assert!(Amdgpu.local(nr::GEM_CREATE, &mut [], &mut guest).is_none());

    let mut state = DriverState::default();
    let mut seen_create = None;
    let id = Amdgpu
        .create_memory_object(8192, &mut state, &mut |ioctl_nr, bytes| {
            let input = DrmAmdgpuGemCreateIn::read_from_bytes(bytes).unwrap();
            seen_create = Some((ioctl_nr, input.bo_size, input.domains, input.domain_flags));
            let mut created = DrmAmdgpuGemCreate::default();
            let out: &mut DrmAmdgpuGemCreateOut =
                zerocopy::transmute_mut!(&mut created.bindgen_union_field[0]);
            out.handle = 42;
            bytes.copy_from_slice(created.as_bytes());
            Ok(())
        })
        .unwrap();
    assert_eq!(id, ObjectId::new(42).unwrap());
    assert_eq!(
        seen_create,
        Some((nr::GEM_CREATE, 8192, u64::from(AMDGPU_GEM_DOMAIN_GTT), 0))
    );
    assert_eq!(
        Amdgpu.create_memory_object(4096, &mut state, &mut |_, bytes| {
            bytes.fill(0);
            Ok(())
        }),
        Err(Errno::EIO)
    );
}

#[test]
fn use_errno_matches_driver_denials() {
    assert_eq!(
        Use::CtxPriority(AMDGPU_CTX_PRIORITY_UNSET).errno(),
        Errno::EINVAL
    );
    assert_eq!(
        Use::CtxPriority(AMDGPU_CTX_PRIORITY_LOW).errno(),
        Errno::EINVAL
    );
    assert_eq!(
        Use::CtxPriority(AMDGPU_CTX_PRIORITY_NORMAL.cast_signed()).errno(),
        Errno::EINVAL
    );
    assert_eq!(
        Use::CtxPriority(AMDGPU_CTX_PRIORITY_HIGH.cast_signed()).errno(),
        Errno::EACCES
    );
    assert_eq!(
        Use::CtxPriority(AMDGPU_CTX_PRIORITY_VERY_HIGH.cast_signed()).errno(),
        Errno::EACCES
    );
    assert_eq!(
        Use::InfoQuery(AMDGPU_INFO_UQ_FW_AREAS).errno(),
        Errno::EOPNOTSUPP
    );
    assert_eq!(Use::InfoQuery(AMDGPU_INFO_DEV_INFO).errno(), Errno::EINVAL);
    assert_eq!(Use::IbFlag(AMDGPU_IB_FLAGS_SECURE).errno(), Errno::EINVAL);
}
