// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeSet, VecDeque};
use std::ffi::c_void;
use std::fs::File;
use std::num::NonZeroU64;
use std::ops::Range as Span;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::slice;
use std::sync::{Arc, Mutex};

use ftlproxy_amdgpu::{DRIVER_NAME, nr};
use ftlproxy_backend_objects::{CallArgs, Failure, Forwarded, Objects, SessionPeers, Shares};
use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::driver::Condition;
use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{
    Completion, Feature, Ioctl, Name, Operation, Registry, Residence, Visitor, Walk,
};
use ftlproxy_exec_local::{LocalSession, NodeFile, SessionTables};
use ftlproxy_executor::{CallError, InProcessSession, discard_events};
use ftlproxy_host_driver::bind::{
    BindCompletion, BindError, MemoryBindError, MemoryBinder, MemoryMap,
};
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_host_driver::{
    DeviceFile, FileCall, HostDriver, HostVendorDriver, Mapped, Node, SessionCall, UserFenceWait,
    page_size,
};
use ftlproxy_log::CountedEngine;
use ftlproxy_residency_direct::Direct;
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::{ioc_nr, ioc_size};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_BO_LIST_OP_UPDATE, AMDGPU_CTX_OP_ALLOC_CTX, AMDGPU_CTX_OP_FREE_CTX,
    AMDGPU_CTX_OP_QUERY_STATE, AMDGPU_CTX_PRIORITY_HIGH, AMDGPU_CTX_PRIORITY_NORMAL,
    AMDGPU_CTX_PRIORITY_VERY_HIGH, AMDGPU_GEM_DOMAIN_GTT, AMDGPU_GEM_DOMAIN_VRAM,
    AMDGPU_GEM_USERPTR_READONLY, AMDGPU_GEM_USERPTR_REGISTER, AMDGPU_GEM_USERPTR_VALIDATE,
    AMDGPU_INFO_UQ_FW_AREAS, AMDGPU_VA_OP_CLEAR, AMDGPU_VA_OP_MAP, AMDGPU_VA_OP_REPLACE,
    AMDGPU_VA_OP_UNMAP, AMDGPU_VM_MTYPE_UC, AMDGPU_VM_PAGE_EXECUTABLE, AMDGPU_VM_PAGE_READABLE,
    AMDGPU_VM_PAGE_WRITEABLE, DRM_IOCTL_AMDGPU_CTX, DRM_IOCTL_AMDGPU_GEM_CREATE,
    DRM_IOCTL_AMDGPU_GEM_USERPTR, DRM_IOCTL_AMDGPU_GEM_VA, DrmAmdgpuBoList, DrmAmdgpuBoListIn,
    DrmAmdgpuCtx, DrmAmdgpuCtxIn, DrmAmdgpuCtxOutBindgenTy1, DrmAmdgpuGemCreate,
    DrmAmdgpuGemCreateIn, DrmAmdgpuGemCreateOut, DrmAmdgpuGemUserptr, DrmAmdgpuGemVa,
    DrmAmdgpuInfo,
};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::pages::{self, PageRun};
use ftlproxy_wire::session::{ObjectId, SessionVm};
use ftlproxy_wire::{Errno, SessionId};
use vm_memory::{GuestAddress, GuestMemoryBackend, GuestMemoryMmap, GuestMemoryRegion};
use zerocopy::{FromBytes, Immutable, IntoBytes};

const GEM_CLOSE_NR: u32 = ioc_nr(DRM_IOCTL_GEM_CLOSE);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Op {
    CreateHost {
        handle: u32,
    },
    Userptr {
        handle: u32,
        addr: u64,
        size: u64,
        flags: u32,
    },
    Va {
        op: u32,
        handle: u32,
        flags: u32,
        va: u64,
        size: u64,
    },
    Close {
        handle: u32,
    },
}

/// A session of `vendor` on the host file `node_file`, alone in its group.
fn local_session<V: HostVendorDriver>(vendor: V, node_file: NodeFile) -> Box<dyn InProcessSession> {
    let tables = SessionTables::default();
    let session = LocalSession::new(
        SessionId(1),
        vendor,
        node_file,
        discard_events(),
        None,
        page_size(),
        tables,
    );
    Box::new(session.unwrap())
}

impl Op {
    fn userptr(handle: u32, addr: u64, size: u64, flags: u32) -> Self {
        Op::Userptr {
            handle,
            addr,
            size,
            flags,
        }
    }

    fn va(op: u32, handle: u32, flags: u32, va: u64, size: u64) -> Self {
        Op::Va {
            op,
            handle,
            flags,
            va,
            size,
        }
    }
}

struct FakeState {
    next_host_bo: u32,
    next_userptr_bo: u32,
    next_ctx: u32,
    open_handles: BTreeSet<u32>,
    userptr_errors: VecDeque<Errno>,
    close_errors: VecDeque<Errno>,
    ops: Vec<Op>,
}

struct FakeAmdgpuNode {
    state: Mutex<FakeState>,
}

impl FakeAmdgpuNode {
    fn new() -> Arc<Self> {
        Arc::new(FakeAmdgpuNode {
            state: Mutex::new(FakeState {
                next_host_bo: 500,
                next_userptr_bo: 1000,
                next_ctx: 800,
                open_handles: BTreeSet::new(),
                userptr_errors: VecDeque::new(),
                close_errors: VecDeque::new(),
                ops: Vec::new(),
            }),
        })
    }

    fn take_ops(&self) -> Vec<Op> {
        std::mem::take(&mut self.state.lock().unwrap().ops)
    }

    fn open_handles(&self) -> BTreeSet<u32> {
        self.state.lock().unwrap().open_handles.clone()
    }

    fn fail_next_userptr(&self, errno: Errno) {
        self.state.lock().unwrap().userptr_errors.push_back(errno);
    }

    fn fail_next_close(&self, errno: Errno) {
        self.state.lock().unwrap().close_errors.push_back(errno);
    }
}

impl DeviceFile for FakeAmdgpuNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: `LocalSession` and `UserptrBinder` pass initialized struct buffers matching
        // `ioc_size(cmd)`.
        let bytes = unsafe { slice::from_raw_parts_mut(arg.cast::<u8>(), ioc_size(cmd)) };
        let mut state = self.state.lock().unwrap();
        match cmd {
            DRM_IOCTL_AMDGPU_GEM_CREATE => {
                let handle = state.next_host_bo;
                state.next_host_bo += 1;
                assert!(state.open_handles.insert(handle));
                let out = DrmAmdgpuGemCreateOut { handle, pad: 0 };
                bytes[..size_of::<DrmAmdgpuGemCreateOut>()].copy_from_slice(out.as_bytes());
                state.ops.push(Op::CreateHost { handle });
                Ok(())
            }
            DRM_IOCTL_AMDGPU_GEM_USERPTR => {
                if let Some(errno) = state.userptr_errors.pop_front() {
                    return Err(errno);
                }
                let mut userptr = DrmAmdgpuGemUserptr::read_from_bytes(bytes).unwrap();
                let handle = state.next_userptr_bo;
                state.next_userptr_bo += 1;
                userptr.handle = handle;
                assert!(state.open_handles.insert(handle));
                bytes.copy_from_slice(userptr.as_bytes());
                state.ops.push(Op::Userptr {
                    handle,
                    addr: userptr.addr,
                    size: userptr.size,
                    flags: userptr.flags,
                });
                Ok(())
            }
            DRM_IOCTL_AMDGPU_GEM_VA => {
                let va = DrmAmdgpuGemVa::read_from_bytes(bytes).unwrap();
                if va.handle != 0 {
                    assert!(
                        state.open_handles.contains(&va.handle),
                        "VA op {} referenced closed/unknown handle {}",
                        va.operation,
                        va.handle
                    );
                }
                state.ops.push(Op::Va {
                    op: va.operation,
                    handle: va.handle,
                    flags: va.flags,
                    va: va.va_address,
                    size: va.map_size,
                });
                Ok(())
            }
            DRM_IOCTL_AMDGPU_CTX => {
                let input = DrmAmdgpuCtxIn::read_from_bytes(bytes).unwrap();
                assert_eq!(input.op, AMDGPU_CTX_OP_ALLOC_CTX);
                let ctx_id = state.next_ctx;
                state.next_ctx += 1;
                let out = DrmAmdgpuCtxOutBindgenTy1 { ctx_id, pad: 0 };
                bytes[..size_of::<DrmAmdgpuCtxOutBindgenTy1>()].copy_from_slice(out.as_bytes());
                Ok(())
            }
            DRM_IOCTL_GEM_CLOSE => {
                if let Some(errno) = state.close_errors.pop_front() {
                    return Err(errno);
                }
                let close = GemCloseArgs::read_from_bytes(bytes).unwrap();
                assert!(
                    state.open_handles.remove(&close.handle),
                    "closed unknown handle {}",
                    close.handle
                );
                state.ops.push(Op::Close {
                    handle: close.handle,
                });
                Ok(())
            }
            other => panic!("unexpected ioctl {other:#x}"),
        }
    }
}

impl Node for FakeAmdgpuNode {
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

struct GuestRamCreate;

impl Walk for GuestRamCreate {
    type Struct = DrmAmdgpuGemCreate;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuGemCreate, v: &mut V) -> Result<(), V::Error> {
        let input: DrmAmdgpuGemCreateIn = *zerocopy::transmute_ref!(s);
        let residence = if input.domains == u64::from(AMDGPU_GEM_DOMAIN_GTT) {
            Residence::GuestRam
        } else {
            Residence::Host
        };
        let out: &mut DrmAmdgpuGemCreateOut =
            zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
        v.names(
            &mut out.handle,
            Name::NewObject {
                size: input.bo_size,
                residence,
                vm: None,
                unknown: Errno::ENOENT,
                export_refused: None,
            },
        )?;
        let input_mut: &mut DrmAmdgpuGemCreateIn = zerocopy::transmute_mut!(s);
        v.scalar(&mut input_mut.bo_size)?;
        v.scalar(&mut input_mut.alignment)?;
        v.scalar(&mut input_mut.domains)?;
        v.scalar(&mut input_mut.domain_flags)
    }
}

#[derive(Clone, Copy)]
struct GuestRamAmdgpu(Vendor);

impl FileRegistry for GuestRamAmdgpu {}

impl Registry for GuestRamAmdgpu {
    fn ioctl<V: Visitor>(&self, ioctl_nr: u32) -> Option<Ioctl<V>> {
        if ioctl_nr == nr::GEM_CREATE {
            Some(Ioctl::new::<GuestRamCreate, DRM_IOCTL_AMDGPU_GEM_CREATE>())
        } else {
            self.0.ioctl(ioctl_nr)
        }
    }

    fn file_vm(&self) -> Option<Completion> {
        self.0.file_vm()
    }
}

impl Policy for GuestRamAmdgpu {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        self.0.check_use(used)
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        self.0.host_rewrite(operation)
    }
}

struct DirectHarness {
    node: Arc<FakeAmdgpuNode>,
    session: Box<dyn InProcessSession>,
    objects: Objects<GuestRamAmdgpu, dyn InProcessSession>,
    memory: GuestMemoryMmap<()>,
    page: u64,
}

impl DirectHarness {
    fn new() -> Self {
        let vendor = Vendor::from_drm_name(DRIVER_NAME.as_bytes()).unwrap();
        let node = FakeAmdgpuNode::new();
        let page = page_size().get();
        let node_file = NodeFile {
            node: node.clone(),
            file: Arc::new(File::open("/dev/null").unwrap()),
        };
        let session = local_session(vendor, node_file);
        let direct = Arc::new(Direct::new(vendor));
        let objects = Objects::new(
            GuestRamAmdgpu(vendor),
            direct.clone(),
            Some(direct),
            None,
            Box::new(crate::NoHold),
            SessionPeers {
                shares: Arc::new(Shares::new(Arc::new(|_| {}))),
                listed: crate::listed_alone(),
            },
            Arc::default(),
        );
        let ram_len = usize::try_from(8 * page).unwrap();
        let memory = GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), ram_len)]).unwrap();
        Self {
            node,
            session,
            objects,
            memory,
            page,
        }
    }

    fn host_addr_of(&self, guest_addr: u64) -> u64 {
        let region = self
            .memory
            .find_region(GuestAddress(guest_addr))
            .expect("guest address in test RAM");
        let offset = usize::try_from(guest_addr - region.start_addr().0).unwrap();
        (region.as_ptr().addr() + offset) as u64
    }

    fn call<T: IntoBytes + FromBytes + Immutable>(
        &mut self,
        ioctl_nr: u32,
        args: &T,
        runs: Option<&[PageRun]>,
    ) -> Result<Result<T, Errno>, Failure> {
        let mut list = Vec::new();
        if let Some(runs) = runs {
            pages::push(&mut list, runs).unwrap();
        }
        let forwarded = self.objects.call(
            &mut *self.session,
            &self.memory,
            CallArgs {
                nr: ioctl_nr,
                args: args.as_bytes(),
                segments: &[],
                pages: &mut list,
                max_return_segments: u32::MAX,
            },
            |_| Ok(()),
        )?;
        let Forwarded::Ready { executed, ended } = forwarded else {
            panic!("expected synchronous Forwarded::Ready");
        };
        assert_eq!(ended, []);
        Ok(match executed.called.result {
            Ok(segments) => {
                assert_eq!(segments, Vec::<u8>::new());
                Ok(T::read_from_bytes(&executed.called.args).unwrap())
            }
            Err(errno) => Err(errno),
        })
    }

    fn create_guest_bo(&mut self, runs: &[PageRun]) -> u32 {
        let size: u64 = runs.iter().map(|run| run.len).sum();
        let input = DrmAmdgpuGemCreateIn {
            bo_size: size,
            alignment: self.page,
            domains: u64::from(AMDGPU_GEM_DOMAIN_GTT),
            domain_flags: 0,
        };
        let create = DrmAmdgpuGemCreate::read_from_bytes(input.as_bytes()).unwrap();
        let returned = self
            .call(nr::GEM_CREATE, &create, Some(runs))
            .unwrap()
            .unwrap();
        DrmAmdgpuGemCreateOut::read_from_prefix(returned.as_bytes())
            .unwrap()
            .0
            .handle
    }

    fn create_host_bo(&mut self, size: u64) -> u32 {
        let input = DrmAmdgpuGemCreateIn {
            bo_size: size,
            alignment: self.page,
            domains: u64::from(AMDGPU_GEM_DOMAIN_VRAM),
            domain_flags: 0,
        };
        let create = DrmAmdgpuGemCreate::read_from_bytes(input.as_bytes()).unwrap();
        let returned = self.call(nr::GEM_CREATE, &create, None).unwrap().unwrap();
        DrmAmdgpuGemCreateOut::read_from_prefix(returned.as_bytes())
            .unwrap()
            .0
            .handle
    }

    fn gem_va(&mut self, va: DrmAmdgpuGemVa) -> Result<Result<Vec<u8>, Errno>, Failure> {
        self.call(nr::GEM_VA, &va, None)
            .map(|result| result.map(|returned| returned.as_bytes().to_vec()))
    }

    fn mappings(&self, handle: u32) -> Vec<(SessionVm, Span<u64>)> {
        self.objects
            .usage()
            .every_mapping_of(ObjectId::new(handle).unwrap())
    }

    fn close_bo(&mut self, handle: u32) {
        let close = GemCloseArgs { handle, pad: 0 };
        let closed = self.call(GEM_CLOSE_NR, &close, None).unwrap().unwrap();
        assert_eq!(closed.handle, handle);
    }
}

fn gem_va(
    handle: u32,
    operation: u32,
    flags: u32,
    va_address: u64,
    map_size: u64,
) -> DrmAmdgpuGemVa {
    DrmAmdgpuGemVa {
        handle,
        operation,
        flags,
        va_address,
        offset_in_bo: 0,
        map_size,
        ..Default::default()
    }
}

#[test]
fn amdgpu_direct_guest_ram_map_and_guest_replace() {
    let mut h = DirectHarness::new();
    let page = h.page;

    let writable_guest = h.create_guest_bo(&[
        PageRun { addr: 0, len: page },
        PageRun {
            addr: 2 * page,
            len: page,
        },
    ]);
    let readonly_guest = h.create_guest_bo(&[PageRun {
        addr: 4 * page,
        len: 2 * page,
    }]);
    let va_base = 0x10_0000;
    let mesa_rwx = AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE | AMDGPU_VM_PAGE_EXECUTABLE;
    let map_mesa = gem_va(
        writable_guest,
        AMDGPU_VA_OP_MAP,
        mesa_rwx,
        va_base,
        2 * page,
    );
    assert_eq!(
        h.gem_va(map_mesa).unwrap(),
        Ok(map_mesa.as_bytes().to_vec())
    );
    let userptr_writable = AMDGPU_GEM_USERPTR_REGISTER | AMDGPU_GEM_USERPTR_VALIDATE;
    let userptr_readonly = userptr_writable | AMDGPU_GEM_USERPTR_READONLY;
    assert_eq!(
        h.node.take_ops(),
        [
            Op::userptr(1000, h.host_addr_of(0), page, userptr_writable),
            Op::va(AMDGPU_VA_OP_MAP, 1000, mesa_rwx, va_base, page),
            Op::userptr(1001, h.host_addr_of(2 * page), page, userptr_writable),
            Op::va(AMDGPU_VA_OP_MAP, 1001, mesa_rwx, va_base + page, page),
        ]
    );
    assert_eq!(
        h.mappings(writable_guest),
        [(SessionVm::OfFile, va_base..va_base + 2 * page)]
    );

    let read_exec = AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_EXECUTABLE;
    let replace_exec = gem_va(
        readonly_guest,
        AMDGPU_VA_OP_REPLACE,
        read_exec,
        va_base,
        2 * page,
    );
    assert_eq!(
        h.gem_va(replace_exec).unwrap(),
        Ok(replace_exec.as_bytes().to_vec())
    );
    assert_eq!(
        h.node.take_ops(),
        [
            Op::va(AMDGPU_VA_OP_CLEAR, 0, 0, va_base, 2 * page),
            Op::Close { handle: 1000 },
            Op::Close { handle: 1001 },
            Op::userptr(1002, h.host_addr_of(4 * page), 2 * page, userptr_readonly),
            Op::va(AMDGPU_VA_OP_MAP, 1002, read_exec, va_base, 2 * page),
        ]
    );

    let replace_data = gem_va(
        readonly_guest,
        AMDGPU_VA_OP_REPLACE,
        AMDGPU_VM_PAGE_READABLE,
        va_base,
        2 * page,
    );
    assert_eq!(
        h.gem_va(replace_data).unwrap(),
        Ok(replace_data.as_bytes().to_vec())
    );
    assert_eq!(
        h.node.take_ops(),
        [
            Op::va(AMDGPU_VA_OP_CLEAR, 0, 0, va_base, 2 * page),
            Op::Close { handle: 1002 },
            Op::userptr(1003, h.host_addr_of(4 * page), 2 * page, userptr_readonly),
            Op::va(
                AMDGPU_VA_OP_MAP,
                1003,
                AMDGPU_VM_PAGE_READABLE,
                va_base,
                2 * page,
            ),
        ]
    );
    assert_eq!(h.mappings(writable_guest), []);
    assert_eq!(
        h.mappings(readonly_guest),
        [(SessionVm::OfFile, va_base..va_base + 2 * page)]
    );

    h.close_bo(readonly_guest);
    h.close_bo(writable_guest);
    assert_eq!(h.node.open_handles(), BTreeSet::new());
}

#[test]
fn amdgpu_direct_host_replace_closes_userptr_without_clear() {
    let mut h = DirectHarness::new();
    let page = h.page;

    let guest_bo = h.create_guest_bo(&[PageRun {
        addr: 4 * page,
        len: 2 * page,
    }]);
    let host_bo = h.create_host_bo(2 * page);
    assert_eq!(h.node.take_ops(), [Op::CreateHost { handle: 500 }]);

    let va_base = 0x10_0000;
    let map_guest = DrmAmdgpuGemVa {
        handle: guest_bo,
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE,
        va_address: va_base,
        offset_in_bo: 0,
        map_size: 2 * page,
        ..Default::default()
    };
    assert_eq!(
        h.gem_va(map_guest).unwrap(),
        Ok(map_guest.as_bytes().to_vec())
    );
    drop(h.node.take_ops());

    let replace_host = DrmAmdgpuGemVa {
        handle: host_bo,
        operation: AMDGPU_VA_OP_REPLACE,
        flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE,
        va_address: va_base,
        offset_in_bo: 0,
        map_size: 2 * page,
        ..Default::default()
    };
    assert_eq!(
        h.gem_va(replace_host).unwrap(),
        Ok(replace_host.as_bytes().to_vec())
    );
    assert_eq!(
        h.node.take_ops(),
        [
            Op::Va {
                op: AMDGPU_VA_OP_REPLACE,
                handle: 500,
                flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE,
                va: va_base,
                size: 2 * page,
            },
            Op::Close { handle: 1000 },
        ],
        "host REPLACE must close replaced userptr handle via on_unmapped without issuing CLEAR"
    );
    assert_eq!(
        h.objects
            .usage()
            .every_mapping_of(ObjectId::new(guest_bo).unwrap()),
        []
    );
    assert_eq!(
        h.objects
            .usage()
            .every_mapping_of(ObjectId::new(host_bo).unwrap()),
        [(SessionVm::OfFile, va_base..va_base + 2 * page)]
    );

    h.close_bo(guest_bo);
    h.close_bo(host_bo);
    assert_eq!(h.node.open_handles(), BTreeSet::new());
}

#[test]
fn amdgpu_direct_guest_ram_unmap_clear_and_close() {
    let mut h = DirectHarness::new();
    let page = h.page;
    let guest_bo = h.create_guest_bo(&[PageRun {
        addr: 4 * page,
        len: 2 * page,
    }]);

    let va_base = 0x20_0000;
    let map = DrmAmdgpuGemVa {
        handle: guest_bo,
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE,
        va_address: va_base,
        offset_in_bo: 0,
        map_size: 2 * page,
        ..Default::default()
    };
    assert_eq!(h.gem_va(map).unwrap(), Ok(map.as_bytes().to_vec()));
    drop(h.node.take_ops());

    let unmap_guest = DrmAmdgpuGemVa {
        operation: AMDGPU_VA_OP_UNMAP,
        flags: 0,
        ..map
    };
    assert_eq!(
        h.gem_va(unmap_guest).unwrap(),
        Ok(unmap_guest.as_bytes().to_vec())
    );
    assert_eq!(
        h.node.take_ops(),
        [
            Op::Va {
                op: AMDGPU_VA_OP_CLEAR,
                handle: 0,
                flags: 0,
                va: va_base,
                size: 2 * page,
            },
            Op::Close { handle: 1000 },
        ]
    );

    assert_eq!(h.gem_va(map).unwrap(), Ok(map.as_bytes().to_vec()));
    drop(h.node.take_ops());
    let clear_zero = DrmAmdgpuGemVa {
        handle: 0,
        operation: AMDGPU_VA_OP_CLEAR,
        flags: 0,
        va_address: va_base,
        offset_in_bo: 0,
        map_size: 2 * page,
        ..Default::default()
    };
    assert_eq!(
        h.gem_va(clear_zero).unwrap(),
        Ok(clear_zero.as_bytes().to_vec())
    );
    assert_eq!(
        h.node.take_ops(),
        [
            Op::Va {
                op: AMDGPU_VA_OP_CLEAR,
                handle: 0,
                flags: 0,
                va: va_base,
                size: 2 * page,
            },
            Op::Close { handle: 1001 },
        ],
        "handle=0 CLEAR forwards once and closes userptr handle via on_unmapped"
    );

    assert_eq!(h.gem_va(map).unwrap(), Ok(map.as_bytes().to_vec()));
    drop(h.node.take_ops());
    h.close_bo(guest_bo);
    assert_eq!(
        h.node.take_ops(),
        [
            Op::Va {
                op: AMDGPU_VA_OP_CLEAR,
                handle: 0,
                flags: 0,
                va: va_base,
                size: 2 * page,
            },
            Op::Close { handle: 1002 },
        ]
    );
    assert_eq!(h.node.open_handles(), BTreeSet::new());
}

#[test]
fn amdgpu_direct_refused_userptr_returns_error_without_losing_session() {
    let mut h = DirectHarness::new();
    let page = h.page;
    let guest_bo = h.create_guest_bo(&[PageRun { addr: 0, len: page }]);
    let map = DrmAmdgpuGemVa {
        handle: guest_bo,
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE,
        va_address: 0x30_0000,
        offset_in_bo: 0,
        map_size: page,
        ..Default::default()
    };

    h.node.fail_next_userptr(Errno::EFAULT);
    assert_eq!(h.gem_va(map).unwrap(), Err(Errno::EFAULT));
    assert_eq!(
        h.objects
            .usage()
            .every_mapping_of(ObjectId::new(guest_bo).unwrap()),
        []
    );

    h.node.fail_next_userptr(Errno::ENOMEM);
    assert_eq!(h.gem_va(map).unwrap(), Err(Errno::ENOMEM));
    assert_eq!(
        h.objects
            .usage()
            .every_mapping_of(ObjectId::new(guest_bo).unwrap()),
        []
    );

    assert_eq!(h.gem_va(map).unwrap(), Ok(map.as_bytes().to_vec()));
    assert_eq!(
        h.objects
            .usage()
            .every_mapping_of(ObjectId::new(guest_bo).unwrap()),
        [(SessionVm::OfFile, 0x30_0000..0x30_0000 + page)]
    );
    h.close_bo(guest_bo);
    assert_eq!(h.node.open_handles(), BTreeSet::new());
}

#[derive(Clone, Copy)]
enum UnfinishedMode {
    Bind,
    Unbind,
}

struct UnfinishedBinder(UnfinishedMode);

impl MemoryBinder for UnfinishedBinder {
    fn bind(&mut self, _: SessionVm, _: &[MemoryMap]) -> Result<(), MemoryBindError> {
        match self.0 {
            UnfinishedMode::Bind => Err(MemoryBindError::Bind(BindError::Unfinished(Errno::EIO))),
            UnfinishedMode::Unbind => Ok(()),
        }
    }

    fn unbind(&mut self, _: SessionVm, _: &[Span<u64>]) -> Result<(), BindError> {
        match self.0 {
            UnfinishedMode::Bind => Ok(()),
            UnfinishedMode::Unbind => Err(BindError::Unfinished(Errno::EIO)),
        }
    }
}

#[derive(Clone, Copy)]
struct UnfinishedVendor {
    vendor: Vendor,
    mode: UnfinishedMode,
}

impl FileRegistry for UnfinishedVendor {}

impl Registry for UnfinishedVendor {
    fn ioctl<V: Visitor>(&self, ioctl_nr: u32) -> Option<Ioctl<V>> {
        self.vendor.ioctl(ioctl_nr)
    }

    fn file_vm(&self) -> Option<Completion> {
        self.vendor.file_vm()
    }
}

impl Policy for UnfinishedVendor {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        self.vendor.check_use(used)
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        self.vendor.host_rewrite(operation)
    }
}

impl HostDriver for UnfinishedVendor {
    fn mmap_offset(&self, _: &dyn Node, _: u32) -> Result<u64, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn user_fence_wait(
        &self,
        _: u64,
        _: Condition,
        _: Option<u32>,
    ) -> Result<Arc<dyn UserFenceWait>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn counted_engine(&self, name: &str) -> CountedEngine {
        CountedEngine::Unknown(name.to_owned())
    }

    fn memory_binder(&self, _: &Arc<dyn Node>) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
        Ok(Box::new(UnfinishedBinder(self.mode)))
    }

    fn bind_completion(&self, _: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn copy_engine(&self, _: &Arc<dyn Node>) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
        Ok(None)
    }

    fn sweep(&self, _: &mut SessionCall<'_>) {}

    fn shared_region_size(
        &self,
        _: &mut FileCall<'_>,
    ) -> Result<Option<NonZeroU64>, RegionSizeError> {
        Ok(None)
    }

    fn queue_banned(&self, _: &dyn Node, _: u32) -> Result<bool, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

#[test]
fn direct_memory_only_unfinished_bind_and_unbind_lose_session() {
    let vendor = Vendor::from_drm_name(DRIVER_NAME.as_bytes()).unwrap();
    let page = page_size().get();
    let ram_len = usize::try_from(4 * page).unwrap();

    for mode in [UnfinishedMode::Bind, UnfinishedMode::Unbind] {
        let node = FakeAmdgpuNode::new();
        let node_file = NodeFile {
            node,
            file: Arc::new(File::open("/dev/null").unwrap()),
        };
        let mut session = local_session(UnfinishedVendor { vendor, mode }, node_file);
        let direct = Arc::new(Direct::new(vendor));
        let mut objects = Objects::new(
            GuestRamAmdgpu(vendor),
            direct.clone(),
            Some(direct),
            None,
            Box::new(crate::NoHold),
            SessionPeers {
                shares: Arc::new(Shares::new(Arc::new(|_| {}))),
                listed: crate::listed_alone(),
            },
            Arc::default(),
        );
        let memory = GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), ram_len)]).unwrap();

        let input = DrmAmdgpuGemCreateIn {
            bo_size: page,
            alignment: page,
            domains: u64::from(AMDGPU_GEM_DOMAIN_GTT),
            domain_flags: 0,
        };
        let create = DrmAmdgpuGemCreate::read_from_bytes(input.as_bytes()).unwrap();
        let mut list = Vec::new();
        pages::push(&mut list, &[PageRun { addr: 0, len: page }]).unwrap();
        let Forwarded::Ready { executed, .. } = objects
            .call(
                &mut *session,
                &memory,
                CallArgs {
                    nr: nr::GEM_CREATE,
                    args: create.as_bytes(),
                    segments: &[],
                    pages: &mut list,
                    max_return_segments: u32::MAX,
                },
                |_| Ok(()),
            )
            .unwrap()
        else {
            panic!("expected Ready");
        };
        let guest_bo = DrmAmdgpuGemCreateOut::read_from_prefix(&executed.called.args)
            .unwrap()
            .0
            .handle;

        let op = match mode {
            UnfinishedMode::Bind => AMDGPU_VA_OP_MAP,
            UnfinishedMode::Unbind => AMDGPU_VA_OP_UNMAP,
        };
        let va = DrmAmdgpuGemVa {
            handle: guest_bo,
            operation: op,
            flags: AMDGPU_VM_PAGE_READABLE,
            va_address: 0x40_0000,
            offset_in_bo: 0,
            map_size: page,
            ..Default::default()
        };
        let result = objects.call(
            &mut *session,
            &memory,
            CallArgs {
                nr: nr::GEM_VA,
                args: va.as_bytes(),
                segments: &[],
                pages: &mut [],
                max_return_segments: u32::MAX,
            },
            |_| Ok(()),
        );
        assert!(matches!(result, Err(Failure::Call(CallError::Lost))));

        let followup = objects.call(
            &mut *session,
            &memory,
            CallArgs {
                nr: nr::GEM_VA,
                args: va.as_bytes(),
                segments: &[],
                pages: &mut [],
                max_return_segments: u32::MAX,
            },
            |_| Ok(()),
        );
        assert!(matches!(followup, Err(Failure::Call(CallError::Lost))));
    }
}

#[test]
fn amdgpu_direct_rejects_mtype_unreadable_and_unaligned_replace_without_clearing() {
    let mut h = DirectHarness::new();
    let page = h.page;
    let guest_bo = h.create_guest_bo(&[PageRun {
        addr: 0,
        len: 2 * page,
    }]);
    let va_base = 0x50_0000;
    let map = gem_va(
        guest_bo,
        AMDGPU_VA_OP_MAP,
        AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_PAGE_WRITEABLE,
        va_base,
        page,
    );
    assert_eq!(h.gem_va(map).unwrap(), Ok(map.as_bytes().to_vec()));
    drop(h.node.take_ops());

    let mtype_uc = gem_va(
        guest_bo,
        AMDGPU_VA_OP_MAP,
        AMDGPU_VM_PAGE_READABLE | AMDGPU_VM_MTYPE_UC,
        va_base + page,
        page,
    );
    assert!(matches!(
        h.gem_va(mtype_uc),
        Err(Failure::Refused {
            errno: Errno::EOPNOTSUPP,
            ..
        })
    ));

    let write_only = gem_va(
        guest_bo,
        AMDGPU_VA_OP_MAP,
        AMDGPU_VM_PAGE_WRITEABLE,
        va_base + page,
        page,
    );
    assert!(matches!(
        h.gem_va(write_only),
        Err(Failure::Refused {
            errno: Errno::EOPNOTSUPP,
            ..
        })
    ));

    let unaligned_replace = DrmAmdgpuGemVa {
        handle: guest_bo,
        operation: AMDGPU_VA_OP_REPLACE,
        flags: AMDGPU_VM_PAGE_READABLE,
        va_address: va_base,
        offset_in_bo: 0x100,
        map_size: page,
        ..Default::default()
    };
    assert!(matches!(
        h.gem_va(unaligned_replace),
        Err(Failure::Refused {
            errno: Errno::EINVAL,
            ..
        })
    ));
    assert_eq!(h.node.take_ops(), []);
    assert_eq!(
        h.mappings(guest_bo),
        [(SessionVm::OfFile, va_base..va_base + page)]
    );

    h.close_bo(guest_bo);
    assert_eq!(h.node.open_handles(), BTreeSet::new());
}

#[test]
fn amdgpu_direct_replace_efault_after_unbind_clears_usage() {
    let mut h = DirectHarness::new();
    let page = h.page;
    let first = h.create_guest_bo(&[PageRun { addr: 0, len: page }]);
    let second = h.create_guest_bo(&[PageRun {
        addr: page,
        len: page,
    }]);
    let va_base = 0x60_0000;
    let map_first = gem_va(
        first,
        AMDGPU_VA_OP_MAP,
        AMDGPU_VM_PAGE_READABLE,
        va_base,
        page,
    );
    assert_eq!(
        h.gem_va(map_first).unwrap(),
        Ok(map_first.as_bytes().to_vec())
    );
    drop(h.node.take_ops());

    h.node.fail_next_userptr(Errno::EFAULT);
    let replace = gem_va(
        second,
        AMDGPU_VA_OP_REPLACE,
        AMDGPU_VM_PAGE_READABLE,
        va_base,
        page,
    );
    assert_eq!(h.gem_va(replace).unwrap(), Err(Errno::EFAULT));
    assert_eq!(
        h.node.take_ops(),
        [
            Op::va(AMDGPU_VA_OP_CLEAR, 0, 0, va_base, page),
            Op::Close { handle: 1000 },
        ]
    );
    assert_eq!(h.mappings(first), []);
    assert_eq!(h.mappings(second), []);

    assert_eq!(h.gem_va(replace).unwrap(), Ok(replace.as_bytes().to_vec()));
    assert_eq!(
        h.mappings(second),
        [(SessionVm::OfFile, va_base..va_base + page)]
    );
    h.close_bo(first);
    h.close_bo(second);
    assert_eq!(h.node.open_handles(), BTreeSet::new());
}

#[test]
fn amdgpu_direct_host_unmap_overlapping_guest_ram_keeps_userptr_open() {
    let mut h = DirectHarness::new();
    let page = h.page;
    let guest_bo = h.create_guest_bo(&[PageRun {
        addr: 0,
        len: 2 * page,
    }]);
    let host_bo = h.create_host_bo(2 * page);
    drop(h.node.take_ops());

    let host_va = 0x70_0000;
    let map_host = gem_va(
        host_bo,
        AMDGPU_VA_OP_MAP,
        AMDGPU_VM_PAGE_READABLE,
        host_va,
        page,
    );
    assert_eq!(
        h.gem_va(map_host).unwrap(),
        Ok(map_host.as_bytes().to_vec())
    );
    let guest_va = host_va + page;
    let map_guest = gem_va(
        guest_bo,
        AMDGPU_VA_OP_MAP,
        AMDGPU_VM_PAGE_READABLE,
        guest_va,
        2 * page,
    );
    assert_eq!(
        h.gem_va(map_guest).unwrap(),
        Ok(map_guest.as_bytes().to_vec())
    );
    drop(h.node.take_ops());

    let unmap_host = gem_va(host_bo, AMDGPU_VA_OP_UNMAP, 0, host_va, 3 * page);
    assert_eq!(
        h.gem_va(unmap_host).unwrap(),
        Ok(unmap_host.as_bytes().to_vec())
    );
    assert_eq!(
        h.node.take_ops(),
        [Op::va(AMDGPU_VA_OP_UNMAP, 500, 0, host_va, 3 * page)]
    );
    assert!(h.node.open_handles().contains(&1000));

    let unmap_guest = gem_va(guest_bo, AMDGPU_VA_OP_UNMAP, 0, guest_va, 2 * page);
    assert_eq!(
        h.gem_va(unmap_guest).unwrap(),
        Ok(unmap_guest.as_bytes().to_vec())
    );
    assert_eq!(
        h.node.take_ops(),
        [
            Op::va(AMDGPU_VA_OP_CLEAR, 0, 0, guest_va, 2 * page),
            Op::Close { handle: 1000 },
        ]
    );

    h.close_bo(guest_bo);
    h.close_bo(host_bo);
    assert_eq!(h.node.open_handles(), BTreeSet::new());
}

#[test]
fn amdgpu_direct_close_handle_failure_in_unbind_and_on_unmapped_loses_session() {
    for via_on_unmapped in [false, true] {
        let mut h = DirectHarness::new();
        let page = h.page;
        let guest_bo = h.create_guest_bo(&[PageRun { addr: 0, len: page }]);
        let host_bo = h.create_host_bo(page);
        let va_base = 0x80_0000;
        let map_guest = gem_va(
            guest_bo,
            AMDGPU_VA_OP_MAP,
            AMDGPU_VM_PAGE_READABLE,
            va_base,
            page,
        );
        assert_eq!(
            h.gem_va(map_guest).unwrap(),
            Ok(map_guest.as_bytes().to_vec())
        );
        drop(h.node.take_ops());

        h.node.fail_next_close(Errno::EIO);
        let trigger = if via_on_unmapped {
            gem_va(
                host_bo,
                AMDGPU_VA_OP_REPLACE,
                AMDGPU_VM_PAGE_READABLE,
                va_base,
                page,
            )
        } else {
            gem_va(guest_bo, AMDGPU_VA_OP_UNMAP, 0, va_base, page)
        };
        assert!(matches!(
            h.gem_va(trigger),
            Err(Failure::Call(CallError::Lost))
        ));
        assert!(matches!(
            h.gem_va(map_guest),
            Err(Failure::Call(CallError::Lost))
        ));
    }
}

#[test]
fn amdgpu_direct_denials_and_refusals_preserve_driver_errnos() {
    let mut h = DirectHarness::new();
    let page = h.page;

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
        let failed = h.call(nr::CTX, &alloc, None).unwrap_err();
        assert_eq!(failed.errno(), Errno::EACCES);
    }
    let bad_priority = ctx_args(AMDGPU_CTX_OP_ALLOC_CTX, 0, 123);
    assert_eq!(
        h.call(nr::CTX, &bad_priority, None).unwrap_err().errno(),
        Errno::EINVAL
    );

    let normal = ctx_args(
        AMDGPU_CTX_OP_ALLOC_CTX,
        0,
        AMDGPU_CTX_PRIORITY_NORMAL.cast_signed(),
    );
    let created = h.call(nr::CTX, &normal, None).unwrap().unwrap();
    let out: &DrmAmdgpuCtxOutBindgenTy1 =
        DrmAmdgpuCtxOutBindgenTy1::ref_from_prefix(created.as_bytes())
            .unwrap()
            .0;
    assert_ne!(out.ctx_id, 0);

    let uq_info = DrmAmdgpuInfo {
        return_pointer: 0,
        return_size: 16,
        query: AMDGPU_INFO_UQ_FW_AREAS,
        ..Default::default()
    };
    assert_eq!(
        h.call(nr::INFO, &uq_info, None).unwrap_err().errno(),
        Errno::EOPNOTSUPP
    );

    let va_no_bo = gem_va(
        0,
        AMDGPU_VA_OP_MAP,
        AMDGPU_VM_PAGE_READABLE,
        0x40_0000,
        page,
    );
    assert_eq!(h.gem_va(va_no_bo).unwrap_err().errno(), Errno::ENOENT);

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
        h.call(nr::BO_LIST, &bo_list_update, None)
            .unwrap_err()
            .errno(),
        Errno::ENOENT
    );

    for op in [AMDGPU_CTX_OP_FREE_CTX, AMDGPU_CTX_OP_QUERY_STATE] {
        let unknown = ctx_args(op, 999, 0);
        assert_eq!(
            h.call(nr::CTX, &unknown, None).unwrap_err().errno(),
            Errno::EINVAL
        );
    }
    assert_eq!(h.node.take_ops(), []);
}
