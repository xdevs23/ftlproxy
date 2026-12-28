// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::num::NonZeroU64;
use std::ops::Range as Span;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::sync::{Arc, Mutex};

use ftlproxy_amdgpu::{Use, info_query, nr};
use ftlproxy_core::driver::Condition;
use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::rewrite::Malformed;
use ftlproxy_core::walk::Feature;
use ftlproxy_host_driver::bind::{
    BindError, GuestBindRewrite, GuestRamObjects, MemoryBindError, MemoryMap, RewrittenBind,
};
use ftlproxy_host_driver::copy::CopyFailure;
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_host_driver::sweep::{Recorded, Replied, SweepReport};
use ftlproxy_host_driver::{DeviceFile, HostDriver, Mapped, Node};
use ftlproxy_log::{CountedClass, CountedEngine};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::ioc_size;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_CHUNK_ID_IB, AMDGPU_CTX_OP_ALLOC_CTX, AMDGPU_CTX_PRIORITY_HIGH,
    AMDGPU_CTX_PRIORITY_NORMAL, AMDGPU_CTX_PRIORITY_VERY_HIGH, AMDGPU_GEM_CREATE_CP_MQD_GFX9,
    AMDGPU_GEM_CREATE_DISCARDABLE, AMDGPU_GEM_CREATE_ENCRYPTED, AMDGPU_GEM_CREATE_PREEMPTIBLE,
    AMDGPU_GEM_CREATE_VM_ALWAYS_VALID, AMDGPU_GEM_DOMAIN_GDS, AMDGPU_GEM_DOMAIN_GTT,
    AMDGPU_GEM_DOMAIN_VRAM, AMDGPU_GEM_OP_GET_GEM_CREATE_INFO, AMDGPU_GEM_USERPTR_READONLY,
    AMDGPU_GEM_USERPTR_REGISTER, AMDGPU_GEM_USERPTR_VALIDATE, AMDGPU_HW_IP_GFX, AMDGPU_HW_IP_NUM,
    AMDGPU_IB_FLAG_CE, AMDGPU_IB_FLAGS_SECURE, AMDGPU_IDS_FLAGS_FUSION, AMDGPU_IDS_FLAGS_TMZ,
    AMDGPU_INFO_ACCEL_WORKING, AMDGPU_INFO_CRTC_FROM_ID, AMDGPU_INFO_DEV_INFO,
    AMDGPU_INFO_FW_VERSION, AMDGPU_INFO_HW_IP_COUNT, AMDGPU_INFO_HW_IP_INFO, AMDGPU_INFO_MEMORY,
    AMDGPU_INFO_UQ_FW_AREAS, AMDGPU_INFO_VIDEO_CAPS, AMDGPU_INFO_VRAM_GTT, AMDGPU_VA_OP_CLEAR,
    AMDGPU_VA_OP_MAP, AMDGPU_VA_OP_REPLACE, AMDGPU_VA_OP_UNMAP, AMDGPU_VM_MTYPE_UC,
    AMDGPU_VM_OP_RESERVE_VMID, AMDGPU_VM_PAGE_EXECUTABLE, AMDGPU_VM_PAGE_NOALLOC,
    AMDGPU_VM_PAGE_PRT, AMDGPU_VM_PAGE_READABLE, AMDGPU_VM_PAGE_WRITEABLE,
    DRM_IOCTL_AMDGPU_GEM_MMAP, DRM_IOCTL_AMDGPU_GEM_USERPTR, DRM_IOCTL_AMDGPU_GEM_VA,
    DrmAmdgpuGemMmap, DrmAmdgpuGemMmapIn, DrmAmdgpuGemMmapOut, DrmAmdgpuGemUserptr, DrmAmdgpuGemVa,
    DrmAmdgpuHeapInfo, DrmAmdgpuInfo, DrmAmdgpuInfoDevice, DrmAmdgpuInfoVramGtt,
    DrmAmdgpuMemoryInfo,
};
use ftlproxy_wire::segment;
use ftlproxy_wire::session::{Compare, ObjectId, SessionVm, VmId};
use ftlproxy_wire::{Called, Errno, SessionFile};
use zerocopy::{FromBytes, IntoBytes};

use crate::AmdgpuHost;

#[derive(Debug, PartialEq, Eq)]
struct Issued {
    cmd: u32,
    arg: Vec<u8>,
}

type Handler = Box<dyn FnMut(u32, &mut [u8]) -> Result<(), Errno> + Send>;

struct FakeNode {
    issued: Mutex<Vec<Issued>>,
    handler: Mutex<Handler>,
}

impl FakeNode {
    fn new(handler: impl FnMut(u32, &mut [u8]) -> Result<(), Errno> + Send + 'static) -> Arc<Self> {
        Arc::new(FakeNode {
            issued: Mutex::new(Vec::new()),
            handler: Mutex::new(Box::new(handler)),
        })
    }

    fn issued(&self) -> Vec<Issued> {
        self.issued.lock().unwrap().clone()
    }
}

impl Clone for Issued {
    fn clone(&self) -> Self {
        Issued {
            cmd: self.cmd,
            arg: self.arg.clone(),
        }
    }
}

impl DeviceFile for FakeNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: tests invoke this via `ftlproxy_host_driver::call` with valid struct buffers
        // matching `ioc_size(cmd)`.
        let bytes = unsafe { std::slice::from_raw_parts_mut(arg.cast::<u8>(), ioc_size(cmd)) };
        self.issued.lock().unwrap().push(Issued {
            cmd,
            arg: bytes.to_vec(),
        });
        (self.handler.lock().unwrap())(cmd, bytes)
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

#[derive(Debug)]
struct Foreign;

impl Feature for Foreign {}

#[test]
fn queue_banned_is_unsupported_and_issues_no_ioctl() {
    let node = FakeNode::new(|_, _| unreachable!("queue_banned must not issue an ioctl"));
    assert_eq!(AmdgpuHost.queue_banned(&*node, 7), Err(Errno::EOPNOTSUPP));
    assert_eq!(node.issued(), []);
}

#[test]
fn policy_allows_safe_uses_denies_unsafe_and_rewrites_dev_info() {
    for ok in [
        Use::GemDomain(u64::from(AMDGPU_GEM_DOMAIN_GTT)),
        Use::GemDomain(u64::from(AMDGPU_GEM_DOMAIN_VRAM)),
        Use::GemCreateFlag(u64::from(AMDGPU_GEM_CREATE_VM_ALWAYS_VALID)),
        Use::GemCreateFlag(u64::from(AMDGPU_GEM_CREATE_DISCARDABLE)),
        Use::CtxOp(AMDGPU_CTX_OP_ALLOC_CTX),
        Use::CtxPriority(AMDGPU_CTX_PRIORITY_NORMAL.cast_signed()),
        Use::VaOp(AMDGPU_VA_OP_MAP),
        Use::VaFlag(AMDGPU_VM_PAGE_READABLE),
        Use::CsChunk(AMDGPU_CHUNK_ID_IB),
        Use::IbFlag(AMDGPU_IB_FLAG_CE),
        Use::InfoQuery(AMDGPU_INFO_DEV_INFO),
        Use::GemOp(AMDGPU_GEM_OP_GET_GEM_CREATE_INFO),
        Use::VmOp(AMDGPU_VM_OP_RESERVE_VMID),
    ] {
        assert_eq!(AmdgpuHost.check_use(&ok), Ok(()), "{ok:?}");
    }

    for (denied, expected_errno) in [
        (
            Use::GemDomain(u64::from(AMDGPU_GEM_DOMAIN_GDS)),
            Errno::EINVAL,
        ),
        (
            Use::GemCreateFlag(u64::from(AMDGPU_GEM_CREATE_ENCRYPTED)),
            Errno::EINVAL,
        ),
        (
            Use::GemCreateFlag(u64::from(AMDGPU_GEM_CREATE_CP_MQD_GFX9)),
            Errno::EINVAL,
        ),
        (
            Use::GemCreateFlag(u64::from(AMDGPU_GEM_CREATE_PREEMPTIBLE)),
            Errno::EINVAL,
        ),
        (
            Use::CtxPriority(AMDGPU_CTX_PRIORITY_HIGH.cast_signed()),
            Errno::EACCES,
        ),
        (
            Use::CtxPriority(AMDGPU_CTX_PRIORITY_VERY_HIGH.cast_signed()),
            Errno::EACCES,
        ),
        (Use::IbFlag(AMDGPU_IB_FLAGS_SECURE), Errno::EINVAL),
        (Use::InfoQuery(AMDGPU_INFO_CRTC_FROM_ID), Errno::EINVAL),
        (Use::InfoQuery(AMDGPU_INFO_UQ_FW_AREAS), Errno::EOPNOTSUPP),
    ] {
        assert_eq!(
            AmdgpuHost.check_use(&denied),
            Err(UseDenied::Use),
            "{denied:?}"
        );
        assert_eq!(denied.errno(), expected_errno, "{denied:?}");
    }

    assert!(matches!(
        AmdgpuHost.check_use(&Foreign),
        Err(UseDenied::ForeignUse(_))
    ));

    let HostRewrite::Data(rewrite) = AmdgpuHost
        .host_rewrite(info_query(AMDGPU_INFO_DEV_INFO))
        .unwrap()
    else {
        panic!("expected Data rewrite");
    };
    let mut dev = DrmAmdgpuInfoDevice {
        ids_flags: u64::from(AMDGPU_IDS_FLAGS_FUSION | AMDGPU_IDS_FLAGS_TMZ),
        userq_ip_mask: 0x7,
        ..Default::default()
    };
    rewrite(dev.as_mut_bytes()).unwrap();
    assert_eq!(dev.ids_flags, u64::from(AMDGPU_IDS_FLAGS_FUSION));
    assert_eq!(dev.userq_ip_mask, 0);

    let mut short = vec![0u8; 160];
    let ids_offset = core::mem::offset_of!(DrmAmdgpuInfoDevice, ids_flags);
    short[ids_offset..ids_offset + 8]
        .copy_from_slice(&u64::from(AMDGPU_IDS_FLAGS_FUSION | AMDGPU_IDS_FLAGS_TMZ).to_ne_bytes());
    rewrite(&mut short).unwrap();
    assert_eq!(
        u64::read_from_bytes(&short[ids_offset..ids_offset + 8]).unwrap(),
        u64::from(AMDGPU_IDS_FLAGS_FUSION)
    );

    let mut oversized = vec![0u8; size_of::<DrmAmdgpuInfoDevice>() + 4];
    assert_eq!(rewrite(&mut oversized), Err(Malformed));
    assert!(
        AmdgpuHost
            .host_rewrite(info_query(AMDGPU_INFO_MEMORY))
            .is_none()
    );
}

#[test]
fn mmap_offset_counted_engine_and_unsupported_methods() {
    let node = FakeNode::new(|cmd, bytes| {
        assert_eq!(cmd, DRM_IOCTL_AMDGPU_GEM_MMAP);
        let input = DrmAmdgpuGemMmapIn::read_from_bytes(bytes).unwrap();
        assert_eq!((input.handle, input.pad), (9, 0));
        let mut out = DrmAmdgpuGemMmap::default();
        let addr: &mut DrmAmdgpuGemMmapOut = zerocopy::transmute_mut!(&mut out);
        addr.addr_ptr = 0x2000_0000;
        bytes.copy_from_slice(out.as_bytes());
        Ok(())
    });
    assert_eq!(AmdgpuHost.mmap_offset(&*node, 9), Ok(0x2000_0000));

    assert_eq!(
        AmdgpuHost.counted_engine("gfx"),
        CountedEngine::Class(CountedClass::Render)
    );
    assert_eq!(
        AmdgpuHost.counted_engine("compute"),
        CountedEngine::Class(CountedClass::Compute)
    );
    assert_eq!(
        AmdgpuHost.counted_engine("dma"),
        CountedEngine::Class(CountedClass::Copy)
    );
    assert_eq!(
        AmdgpuHost.counted_engine("dec"),
        CountedEngine::Class(CountedClass::VideoDecode)
    );
    assert_eq!(
        AmdgpuHost.counted_engine("vpe"),
        CountedEngine::Class(CountedClass::VideoEnhance)
    );
    assert_eq!(
        AmdgpuHost.counted_engine("other"),
        CountedEngine::Unknown("other".to_owned())
    );

    let condition = Condition {
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
    };
    assert_eq!(
        AmdgpuHost.user_fence_wait(0x1000, condition, None).err(),
        Some(Errno::EOPNOTSUPP)
    );
    assert_eq!(
        AmdgpuHost.bind_completion(None).err(),
        Some(Errno::EOPNOTSUPP)
    );
    let failing: Arc<dyn Node> = FakeNode::new(|_, _| Err(Errno::ENODEV));
    assert_eq!(
        AmdgpuHost.copy_engine(&failing).err(),
        Some(CopyFailure {
            step: "query",
            errno: Some(Errno::ENODEV),
        })
    );
}

#[test]
fn userptr_binder_binds_unbinds_and_closes_handle() {
    let mut next_handle = 100u32;
    let node = FakeNode::new(move |cmd, bytes| match cmd {
        DRM_IOCTL_AMDGPU_GEM_USERPTR => {
            let mut u = DrmAmdgpuGemUserptr::read_from_bytes(bytes).unwrap();
            u.handle = next_handle;
            next_handle += 1;
            bytes.copy_from_slice(u.as_bytes());
            Ok(())
        }
        DRM_IOCTL_AMDGPU_GEM_VA | DRM_IOCTL_GEM_CLOSE => Ok(()),
        other => panic!("unexpected ioctl {other:#x}"),
    });
    let shared: Arc<dyn Node> = node.clone();
    let mut binder = AmdgpuHost.memory_binder(&shared).unwrap();

    // Created VM is refused without issuing any ioctl.
    let created = SessionVm::Created(VmId::new(1).unwrap());
    assert_eq!(
        binder.bind(created, &[]),
        Err(MemoryBindError::Bind(BindError::Refused(Errno::EINVAL)))
    );
    let refused_span = 0x1000..0x2000;
    assert_eq!(
        binder.unbind(created, core::slice::from_ref(&refused_span)),
        Err(BindError::Refused(Errno::EINVAL))
    );
    assert_eq!(node.issued().len(), 0);

    // SAFETY: fake node never dereferences host addresses.
    let maps = [
        unsafe { MemoryMap::new(0x1_0000, 0x10_0000, 0x2000, false, true) },
        unsafe { MemoryMap::new(0x2_0000, 0x20_0000, 0x1000, true, false) },
    ];
    binder.bind(SessionVm::OfFile, &maps).unwrap();
    let issued = node.issued();
    assert_eq!(issued.len(), 4);
    let u0 = DrmAmdgpuGemUserptr::read_from_bytes(&issued[0].arg).unwrap();
    assert_eq!(
        (u0.addr, u0.size, u0.flags),
        (
            0x1_0000,
            0x2000,
            AMDGPU_GEM_USERPTR_REGISTER | AMDGPU_GEM_USERPTR_VALIDATE
        )
    );
    let va0 = DrmAmdgpuGemVa::read_from_bytes(&issued[1].arg).unwrap();
    assert_eq!(
        (
            va0.handle,
            va0.operation,
            va0.flags,
            va0.va_address,
            va0.map_size
        ),
        (
            100,
            AMDGPU_VA_OP_MAP,
            AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE | AMDGPU_VM_PAGE_EXECUTABLE,
            0x10_0000,
            0x2000
        )
    );
    let u1 = DrmAmdgpuGemUserptr::read_from_bytes(&issued[2].arg).unwrap();
    assert_eq!(
        u1.flags,
        AMDGPU_GEM_USERPTR_REGISTER | AMDGPU_GEM_USERPTR_VALIDATE | AMDGPU_GEM_USERPTR_READONLY
    );
    let va1 = DrmAmdgpuGemVa::read_from_bytes(&issued[3].arg).unwrap();
    assert_eq!(va1.flags, AMDGPU_VM_PAGE_READABLE);

    // Partial unbind of handle 100 does not close it; unbinding the rest closes handle 100.
    let first_half = 0x10_0000..0x10_1000;
    let second_half = 0x10_1000..0x10_2000;
    binder
        .unbind(SessionVm::OfFile, core::slice::from_ref(&first_half))
        .unwrap();
    assert_eq!(node.issued().len(), 5);
    binder
        .unbind(SessionVm::OfFile, core::slice::from_ref(&second_half))
        .unwrap();
    let issued = node.issued();
    assert_eq!(issued.len(), 7);
    assert_eq!(issued[5].cmd, DRM_IOCTL_AMDGPU_GEM_VA);
    let clear = DrmAmdgpuGemVa::read_from_bytes(&issued[5].arg).unwrap();
    assert_eq!(
        (clear.operation, clear.va_address, clear.map_size),
        (AMDGPU_VA_OP_CLEAR, 0x10_1000, 0x1000)
    );
    assert_eq!(issued[6].cmd, DRM_IOCTL_GEM_CLOSE);
    let close = GemCloseArgs::read_from_bytes(&issued[6].arg).unwrap();
    assert_eq!(close.handle, 100);
}

#[test]
fn userptr_binder_rolls_back_on_batch_failure() {
    // SAFETY: fake node never dereferences host addresses.
    let maps = [
        unsafe { MemoryMap::new(0x1_0000, 0x10_0000, 0x2000, false, false) },
        unsafe { MemoryMap::new(0x2_0000, 0x20_0000, 0x1000, true, false) },
    ];
    let mut call_count = 0usize;
    let failing = FakeNode::new(move |cmd, bytes| {
        call_count += 1;
        match (call_count, cmd) {
            (1, DRM_IOCTL_AMDGPU_GEM_USERPTR) => {
                let mut u = DrmAmdgpuGemUserptr::read_from_bytes(bytes).unwrap();
                u.handle = 55;
                bytes.copy_from_slice(u.as_bytes());
                Ok(())
            }
            (3, DRM_IOCTL_AMDGPU_GEM_USERPTR) => Err(Errno::EFAULT),
            (_, DRM_IOCTL_AMDGPU_GEM_VA | DRM_IOCTL_GEM_CLOSE) => Ok(()),
            other => panic!("unexpected {other:?}"),
        }
    });
    let shared_failing: Arc<dyn Node> = failing.clone();
    let mut failing_binder = AmdgpuHost.memory_binder(&shared_failing).unwrap();
    assert_eq!(
        failing_binder.bind(SessionVm::OfFile, &maps),
        Err(MemoryBindError::Unreachable)
    );
    let ops = failing.issued();
    assert_eq!(ops.len(), 5);
    assert_eq!(ops[3].cmd, DRM_IOCTL_AMDGPU_GEM_VA);
    assert_eq!(
        DrmAmdgpuGemVa::read_from_bytes(&ops[3].arg)
            .unwrap()
            .operation,
        AMDGPU_VA_OP_CLEAR
    );
    assert_eq!(ops[4].cmd, DRM_IOCTL_GEM_CLOSE);
    assert_eq!(
        GemCloseArgs::read_from_bytes(&ops[4].arg).unwrap().handle,
        55
    );
}

fn segment_of(bytes: &[u8]) -> Vec<u8> {
    let mut list = Vec::new();
    let len = u32::try_from(bytes.len()).unwrap();
    segment::push(&mut list, len)
        .unwrap()
        .copy_from_slice(bytes);
    list
}

#[test]
fn shared_region_size_uses_vram_total_heap_size() {
    let mem = DrmAmdgpuMemoryInfo {
        vram: DrmAmdgpuHeapInfo {
            total_heap_size: 12 << 30,
            ..Default::default()
        },
        ..Default::default()
    };
    let size = AmdgpuHost
        .shared_region_size(&mut |file, ioctl_nr, args, _| {
            assert_eq!(file, SessionFile::Render);
            assert_eq!(ioctl_nr, nr::INFO);
            let info = DrmAmdgpuInfo::read_from_bytes(args).unwrap();
            assert_eq!(info.query, AMDGPU_INFO_MEMORY);
            Some(Called {
                result: Ok(segment_of(mem.as_bytes())),
                args: args.to_vec(),
            })
        })
        .unwrap();
    assert_eq!(size, NonZeroU64::new(32 << 30));

    assert_eq!(
        AmdgpuHost.shared_region_size(&mut |_, _, _, _| None),
        Err(RegionSizeError::NotRun)
    );
}

fn run_fake_sweep() -> Vec<Recorded> {
    let mut recorded = Vec::new();
    let mem = DrmAmdgpuMemoryInfo {
        vram: DrmAmdgpuHeapInfo {
            total_heap_size: 8 << 30,
            usable_heap_size: 7 << 30,
            heap_usage: 1 << 30,
            max_allocation: 6 << 30,
        },
        cpu_accessible_vram: DrmAmdgpuHeapInfo::default(),
        gtt: DrmAmdgpuHeapInfo {
            total_heap_size: 16 << 30,
            usable_heap_size: 15 << 30,
            heap_usage: 2 << 30,
            max_allocation: 12 << 30,
        },
    };
    let vg = DrmAmdgpuInfoVramGtt {
        vram_size: 8 << 30,
        vram_cpu_accessible_size: 8 << 30,
        gtt_size: 16 << 30,
    };

    AmdgpuHost.sweep(&mut |ioctl_nr, args, segments| {
        assert_eq!(ioctl_nr, nr::INFO);
        let info = DrmAmdgpuInfo::read_from_bytes(args).unwrap();
        let reply_seg = match info.query {
            AMDGPU_INFO_ACCEL_WORKING => Ok(segment_of(1u32.as_bytes())),
            AMDGPU_INFO_MEMORY => Ok(segment_of(mem.as_bytes())),
            AMDGPU_INFO_VRAM_GTT => Ok(segment_of(vg.as_bytes())),
            AMDGPU_INFO_HW_IP_COUNT => {
                let count = u32::from(info.anon_1.bindgen_union_field[0] == AMDGPU_HW_IP_GFX);
                Ok(segment_of(count.as_bytes()))
            }
            _ => Err(Errno::ENOENT),
        };
        let reply = match &reply_seg {
            Ok(seg) => Replied::Returned {
                args: args.to_vec(),
                segments: seg.clone(),
            },
            Err(errno) => Replied::Failed {
                args: args.to_vec(),
                errno: *errno,
            },
        };
        recorded.push(Recorded {
            nr: ioctl_nr,
            args: args.to_vec(),
            segments: segments.to_vec(),
            reply,
        });
        Some(Called {
            result: reply_seg,
            args: args.to_vec(),
        })
    });
    recorded
}

#[test]
fn sweep_and_report_decode_queries_and_list_guest_rewritten_pointers() {
    let recorded = run_fake_sweep();
    let queries = |pred: &dyn Fn(&DrmAmdgpuInfo) -> bool| {
        recorded
            .iter()
            .filter_map(|call| DrmAmdgpuInfo::read_from_bytes(&call.args).ok())
            .filter(pred)
            .count()
    };
    assert!(
        queries(&|info| {
            info.query == AMDGPU_INFO_HW_IP_INFO
                && info.anon_1.bindgen_union_field[0] == AMDGPU_HW_IP_GFX
        }) > 0
    );
    assert_eq!(
        queries(&|info| info.query == AMDGPU_INFO_HW_IP_COUNT),
        AMDGPU_HW_IP_NUM as usize
    );
    assert!(queries(&|info| info.query == AMDGPU_INFO_VIDEO_CAPS) > 0);
    assert!(queries(&|info| info.query == AMDGPU_INFO_FW_VERSION) > 0);

    let report = AmdgpuHost.report_sweep(&recorded).unwrap();
    assert_eq!(report["accel_working"]["data"], 1);
    assert_eq!(
        report["memory"]["data"]["vram"]["total_heap_size"],
        8u64 << 30
    );
    assert_eq!(report["vram_gtt"]["data"]["gtt_size"], 16u64 << 30);

    let rewritten: BTreeSet<String> = AmdgpuHost
        .guest_rewritten(&report)
        .unwrap()
        .into_iter()
        .map(|pointer| pointer.to_string())
        .collect();
    assert_eq!(
        rewritten,
        BTreeSet::from([
            "/memory/data/gtt/heap_usage".to_owned(),
            "/memory/data/gtt/max_allocation".to_owned(),
            "/memory/data/gtt/total_heap_size".to_owned(),
            "/memory/data/gtt/usable_heap_size".to_owned(),
            "/vram_gtt/data/gtt_size".to_owned(),
        ])
    );
}

#[test]
fn userptr_binder_unbind_closes_remaining_handles_after_close_error() {
    let mut next_handle = 200u32;
    let node = FakeNode::new(move |cmd, bytes| match cmd {
        DRM_IOCTL_AMDGPU_GEM_USERPTR => {
            let mut u = DrmAmdgpuGemUserptr::read_from_bytes(bytes).unwrap();
            u.handle = next_handle;
            next_handle += 1;
            bytes.copy_from_slice(u.as_bytes());
            Ok(())
        }
        DRM_IOCTL_AMDGPU_GEM_VA => Ok(()),
        DRM_IOCTL_GEM_CLOSE => {
            let close = GemCloseArgs::read_from_bytes(bytes).unwrap();
            if close.handle == 200 {
                Err(Errno::EIO)
            } else {
                Ok(())
            }
        }
        other => panic!("unexpected ioctl {other:#x}"),
    });
    let shared: Arc<dyn Node> = node.clone();
    let mut binder = AmdgpuHost.memory_binder(&shared).unwrap();
    // SAFETY: fake node never dereferences host addresses.
    let maps = [
        unsafe { MemoryMap::new(0x1_0000, 0x10_0000, 0x1000, false, false) },
        unsafe { MemoryMap::new(0x2_0000, 0x10_1000, 0x1000, false, false) },
    ];
    binder.bind(SessionVm::OfFile, &maps).unwrap();

    let combined = 0x10_0000..0x10_2000;
    assert_eq!(
        binder.unbind(SessionVm::OfFile, core::slice::from_ref(&combined)),
        Err(BindError::Unfinished(Errno::EIO))
    );
    let closed: Vec<u32> = node
        .issued()
        .iter()
        .filter(|op| op.cmd == DRM_IOCTL_GEM_CLOSE)
        .map(|op| GemCloseArgs::read_from_bytes(&op.arg).unwrap().handle)
        .collect();
    assert_eq!(closed, [200, 201]);
}

#[test]
fn userptr_binder_on_unmapped_closes_orphaned_handles_without_clearing_va() {
    let mut next_handle = 300u32;
    let node = FakeNode::new(move |cmd, bytes| match cmd {
        DRM_IOCTL_AMDGPU_GEM_USERPTR => {
            let mut u = DrmAmdgpuGemUserptr::read_from_bytes(bytes).unwrap();
            u.handle = next_handle;
            next_handle += 1;
            bytes.copy_from_slice(u.as_bytes());
            Ok(())
        }
        DRM_IOCTL_AMDGPU_GEM_VA | DRM_IOCTL_GEM_CLOSE => Ok(()),
        other => panic!("unexpected ioctl {other:#x}"),
    });
    let shared: Arc<dyn Node> = node.clone();
    let mut binder = AmdgpuHost.memory_binder(&shared).unwrap();
    // SAFETY: fake node never dereferences host addresses.
    let maps = [unsafe { MemoryMap::new(0x1_0000, 0x10_0000, 0x2000, false, false) }];
    binder.bind(SessionVm::OfFile, &maps).unwrap();
    assert_eq!(node.issued().len(), 2);

    let created = SessionVm::Created(VmId::new(1).unwrap());
    let full = 0x10_0000..0x10_2000;
    assert_eq!(
        binder.on_unmapped(created, core::slice::from_ref(&full)),
        Err(BindError::Refused(Errno::EINVAL))
    );
    assert_eq!(node.issued().len(), 2);

    let first_half = 0x10_0000..0x10_1000;
    let second_half = 0x10_1000..0x10_2000;
    assert_eq!(
        binder.on_unmapped(SessionVm::OfFile, core::slice::from_ref(&first_half)),
        Ok(())
    );
    assert_eq!(node.issued().len(), 2);

    assert_eq!(
        binder.on_unmapped(SessionVm::OfFile, core::slice::from_ref(&second_half)),
        Ok(())
    );
    let issued = node.issued();
    assert_eq!(issued.len(), 3);
    assert_eq!(issued[2].cmd, DRM_IOCTL_GEM_CLOSE);
    assert_eq!(
        GemCloseArgs::read_from_bytes(&issued[2].arg)
            .unwrap()
            .handle,
        300
    );
}

#[test]
fn userptr_binder_on_unmapped_reports_close_failure_as_unfinished() {
    let node = FakeNode::new(move |cmd, bytes| match cmd {
        DRM_IOCTL_AMDGPU_GEM_USERPTR => {
            let mut u = DrmAmdgpuGemUserptr::read_from_bytes(bytes).unwrap();
            u.handle = 310;
            bytes.copy_from_slice(u.as_bytes());
            Ok(())
        }
        DRM_IOCTL_AMDGPU_GEM_VA => Ok(()),
        DRM_IOCTL_GEM_CLOSE => Err(Errno::EIO),
        other => panic!("unexpected ioctl {other:#x}"),
    });
    let shared: Arc<dyn Node> = node.clone();
    let mut binder = AmdgpuHost.memory_binder(&shared).unwrap();
    // SAFETY: fake node never dereferences host addresses.
    let maps = [unsafe { MemoryMap::new(0x1_0000, 0x10_0000, 0x1000, false, false) }];
    binder.bind(SessionVm::OfFile, &maps).unwrap();
    let span = 0x10_0000..0x10_1000;
    assert_eq!(
        binder.on_unmapped(SessionVm::OfFile, core::slice::from_ref(&span)),
        Err(BindError::Unfinished(Errno::EIO))
    );
}

#[derive(Debug, PartialEq, Eq)]
enum GuestBindEvent {
    Unmap(Span<u64>),
    Map {
        object: ObjectId,
        offset: u64,
        range: u64,
        addr: u64,
        read_only: bool,
        executable: bool,
    },
    Finish,
}

struct FakeGuestRamObjects {
    guest_ram: BTreeSet<ObjectId>,
    events: Vec<GuestBindEvent>,
}

impl FakeGuestRamObjects {
    fn new(guest_id: ObjectId) -> Self {
        Self {
            guest_ram: BTreeSet::from([guest_id]),
            events: Vec::new(),
        }
    }
}

impl GuestRamObjects for FakeGuestRamObjects {
    fn is_in_guest_ram(&mut self, object: ObjectId) -> bool {
        self.guest_ram.contains(&object)
    }

    fn map_pages(
        &mut self,
        object: ObjectId,
        offset: u64,
        range: u64,
        addr: u64,
        read_only: bool,
        executable: bool,
    ) -> Result<Vec<MemoryMap>, Errno> {
        self.events.push(GuestBindEvent::Map {
            object,
            offset,
            range,
            addr,
            read_only,
            executable,
        });
        // SAFETY: test never issues an ioctl or dereferences host addresses.
        Ok(vec![unsafe {
            MemoryMap::new(0x1_0000, addr, range, read_only, executable)
        }])
    }

    fn mapped_spans(&mut self, _: ObjectId) -> Vec<Span<u64>> {
        unreachable!()
    }

    fn unmap(&mut self, span: Span<u64>) {
        self.events.push(GuestBindEvent::Unmap(span));
    }

    fn finish_operation(&mut self) -> Result<(), Errno> {
        self.events.push(GuestBindEvent::Finish);
        Ok(())
    }
}

#[test]
fn rewrite_guest_bind_maps_and_replaces_guest_ram_as_memory_only() {
    let guest_id = ObjectId::new(7).unwrap();
    let mut objects = FakeGuestRamObjects::new(guest_id);

    let read_only_map = DrmAmdgpuGemVa {
        handle: guest_id.get(),
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE,
        va_address: 0x10_0000,
        offset_in_bo: 0x1000,
        map_size: 0x2000,
        ..Default::default()
    };
    let RewrittenBind::MemoryOnly { args } = AmdgpuHost
        .rewrite_guest_bind(read_only_map.as_bytes(), &[], &mut objects)
        .unwrap()
    else {
        panic!("expected MemoryOnly for GuestRam MAP");
    };
    assert_eq!(args, read_only_map.as_bytes());
    assert_eq!(
        objects.events,
        [
            GuestBindEvent::Map {
                object: guest_id,
                offset: 0x1000,
                range: 0x2000,
                addr: 0x10_0000,
                read_only: true,
                executable: false,
            },
            GuestBindEvent::Finish,
        ]
    );
    objects.events.clear();

    let writable_exec_map = DrmAmdgpuGemVa {
        flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE | AMDGPU_VM_PAGE_EXECUTABLE,
        ..read_only_map
    };
    assert!(matches!(
        AmdgpuHost
            .rewrite_guest_bind(writable_exec_map.as_bytes(), &[], &mut objects)
            .unwrap(),
        RewrittenBind::MemoryOnly { .. }
    ));
    assert_eq!(
        objects.events,
        [
            GuestBindEvent::Map {
                object: guest_id,
                offset: 0x1000,
                range: 0x2000,
                addr: 0x10_0000,
                read_only: false,
                executable: true,
            },
            GuestBindEvent::Finish,
        ]
    );
    objects.events.clear();

    let replace_guest = DrmAmdgpuGemVa {
        operation: AMDGPU_VA_OP_REPLACE,
        flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_EXECUTABLE,
        ..read_only_map
    };
    assert!(matches!(
        AmdgpuHost
            .rewrite_guest_bind(replace_guest.as_bytes(), &[], &mut objects)
            .unwrap(),
        RewrittenBind::MemoryOnly { .. }
    ));
    assert_eq!(
        objects.events,
        [
            GuestBindEvent::Unmap(0x10_0000..0x10_2000),
            GuestBindEvent::Map {
                object: guest_id,
                offset: 0x1000,
                range: 0x2000,
                addr: 0x10_0000,
                read_only: true,
                executable: true,
            },
            GuestBindEvent::Finish,
        ]
    );
}

#[test]
fn rewrite_guest_bind_unmaps_and_clears_guest_ram_as_memory_only() {
    let guest_id = ObjectId::new(7).unwrap();
    let mut objects = FakeGuestRamObjects::new(guest_id);

    for op in [AMDGPU_VA_OP_UNMAP, AMDGPU_VA_OP_CLEAR] {
        let va = DrmAmdgpuGemVa {
            handle: guest_id.get(),
            operation: op,
            flags: 0,
            va_address: 0x10_0000,
            offset_in_bo: 0x1000,
            map_size: 0x2000,
            ..Default::default()
        };
        let RewrittenBind::MemoryOnly { args } = AmdgpuHost
            .rewrite_guest_bind(va.as_bytes(), &[], &mut objects)
            .unwrap()
        else {
            panic!("expected MemoryOnly for GuestRam op {op}");
        };
        assert_eq!(args, va.as_bytes());
        assert_eq!(
            objects.events,
            [
                GuestBindEvent::Unmap(0x10_0000..0x10_2000),
                GuestBindEvent::Finish,
            ]
        );
        objects.events.clear();
    }
}

#[test]
fn rewrite_guest_bind_passes_through_host_and_zero_handle_va_ops() {
    let guest_id = ObjectId::new(7).unwrap();
    let mut objects = FakeGuestRamObjects::new(guest_id);

    for (handle, op, flags, unmaps_range) in [
        (9, AMDGPU_VA_OP_MAP, AMDGPU_VM_PAGE_READABLE, false),
        (9, AMDGPU_VA_OP_REPLACE, AMDGPU_VM_PAGE_READABLE, true),
        (9, AMDGPU_VA_OP_UNMAP, 0, false),
        (0, AMDGPU_VA_OP_CLEAR, 0, true),
        (0, AMDGPU_VA_OP_MAP, AMDGPU_VM_PAGE_PRT, false),
    ] {
        let va = DrmAmdgpuGemVa {
            handle,
            operation: op,
            flags,
            va_address: 0x40_0000,
            offset_in_bo: 0,
            map_size: 0x2000,
            ..Default::default()
        };
        let RewrittenBind::Ioctl { args, segments } = AmdgpuHost
            .rewrite_guest_bind(va.as_bytes(), &[1, 2, 3], &mut objects)
            .unwrap()
        else {
            panic!("expected Ioctl for host/zero handle op {op}");
        };
        assert_eq!(args, va.as_bytes());
        assert_eq!(segments, [1, 2, 3]);
        let expected = if unmaps_range {
            vec![
                GuestBindEvent::Unmap(0x40_0000..0x40_2000),
                GuestBindEvent::Finish,
            ]
        } else {
            vec![GuestBindEvent::Finish]
        };
        assert_eq!(objects.events, expected);
        objects.events.clear();
    }
}

#[test]
fn rewrite_guest_bind_rejects_invalid_flags_sizes_and_ops() {
    let guest_id = ObjectId::new(7).unwrap();
    let mut objects = FakeGuestRamObjects::new(guest_id);
    let base_guest = DrmAmdgpuGemVa {
        handle: guest_id.get(),
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE,
        va_address: 0x10_0000,
        offset_in_bo: 0x1000,
        map_size: 0x2000,
        ..Default::default()
    };
    for (va, expected) in [
        (
            DrmAmdgpuGemVa {
                flags: AMDGPU_VM_PAGE_WRITEABLE,
                ..base_guest
            },
            Errno::EOPNOTSUPP,
        ),
        (
            DrmAmdgpuGemVa {
                flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_MTYPE_UC,
                ..base_guest
            },
            Errno::EOPNOTSUPP,
        ),
        (
            DrmAmdgpuGemVa {
                operation: AMDGPU_VA_OP_REPLACE,
                flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_MTYPE_UC,
                ..base_guest
            },
            Errno::EOPNOTSUPP,
        ),
        (
            DrmAmdgpuGemVa {
                flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_NOALLOC,
                ..base_guest
            },
            Errno::EINVAL,
        ),
        (
            DrmAmdgpuGemVa {
                flags: AMDGPU_VM_PAGE_PRT,
                ..base_guest
            },
            Errno::EINVAL,
        ),
        (
            DrmAmdgpuGemVa {
                map_size: 0,
                ..base_guest
            },
            Errno::EINVAL,
        ),
        (
            DrmAmdgpuGemVa {
                va_address: u64::MAX,
                map_size: 0x1000,
                ..base_guest
            },
            Errno::EINVAL,
        ),
        (
            DrmAmdgpuGemVa {
                operation: 99,
                ..base_guest
            },
            Errno::EINVAL,
        ),
    ] {
        assert_eq!(
            AmdgpuHost
                .rewrite_guest_bind(va.as_bytes(), &[], &mut objects)
                .err(),
            Some(expected)
        );
        assert_eq!(objects.events, []);
    }
}

#[test]
fn rewrite_guest_bind_rejects_unaligned_guest_ram_replace_before_unmap() {
    let guest_id = ObjectId::new(7).unwrap();
    let mut objects = FakeGuestRamObjects::new(guest_id);
    let base_replace = DrmAmdgpuGemVa {
        handle: guest_id.get(),
        operation: AMDGPU_VA_OP_REPLACE,
        flags: AMDGPU_VM_PAGE_READABLE,
        va_address: 0x10_0000,
        offset_in_bo: 0x1000,
        map_size: 0x2000,
        ..Default::default()
    };
    for unaligned in [
        DrmAmdgpuGemVa {
            offset_in_bo: 0x100,
            ..base_replace
        },
        DrmAmdgpuGemVa {
            va_address: 0x10_0100,
            ..base_replace
        },
        DrmAmdgpuGemVa {
            map_size: 0x1100,
            ..base_replace
        },
    ] {
        assert_eq!(
            AmdgpuHost
                .rewrite_guest_bind(unaligned.as_bytes(), &[], &mut objects)
                .err(),
            Some(Errno::EINVAL)
        );
        assert_eq!(objects.events, []);
    }
}

#[test]
fn sweep_stops_immediately_when_session_closes() {
    let mut calls = 0usize;
    AmdgpuHost.sweep(&mut |_, _, _| {
        calls += 1;
        None
    });
    assert_eq!(calls, 1);
}
