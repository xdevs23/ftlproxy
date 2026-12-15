// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::c_void;
use std::fs::File;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::os::unix::thread::RawPthread;
use std::ptr;
use std::slice;
use std::sync::{Arc, Mutex};

use ftlproxy_host_driver::copy::{CopyFailure, ObjectHandle, Part};
use ftlproxy_host_driver::{DeviceFile, HostDriver, Mapped, Node};
use ftlproxy_uapi::drm::{
    DRM_IOCTL_GEM_CLOSE, DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_DESTROY,
    DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT, DrmGemClose, DrmSyncobjCreate, DrmSyncobjDestroy,
    DrmSyncobjTimelineWait,
};
use ftlproxy_uapi::ioc_size;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_CHUNK_ID_BO_HANDLES, AMDGPU_CHUNK_ID_IB, AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL,
    AMDGPU_CTX_OP_ALLOC_CTX, AMDGPU_CTX_OP_FREE_CTX, AMDGPU_CTX_OP_QUERY_STATE2,
    AMDGPU_CTX_QUERY2_FLAGS_RESET, AMDGPU_HW_IP_DMA, AMDGPU_INFO_DEV_INFO, AMDGPU_INFO_HW_IP_INFO,
    AMDGPU_VA_OP_CLEAR, AMDGPU_VA_OP_MAP, AMDGPU_VM_PAGE_READABLE, AMDGPU_VM_PAGE_WRITEABLE,
    DRM_IOCTL_AMDGPU_CS, DRM_IOCTL_AMDGPU_CTX, DRM_IOCTL_AMDGPU_GEM_CREATE,
    DRM_IOCTL_AMDGPU_GEM_VA, DRM_IOCTL_AMDGPU_INFO, DrmAmdgpuBoListEntry, DrmAmdgpuBoListIn,
    DrmAmdgpuCsChunk, DrmAmdgpuCsChunkIb, DrmAmdgpuCsChunkSyncobj, DrmAmdgpuCsIn, DrmAmdgpuCtxIn,
    DrmAmdgpuCtxOutBindgenTy1, DrmAmdgpuCtxOutBindgenTy2, DrmAmdgpuGemCreateIn,
    DrmAmdgpuGemCreateOut, DrmAmdgpuGemVa, DrmAmdgpuInfo, DrmAmdgpuInfoBindgenTy1BindgenTy2,
    DrmAmdgpuInfoDevice, DrmAmdgpuInfoHwIp,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::SessionVm;
use zerocopy::{FromBytes, IntoBytes};

use super::ib::{SdmaIb, SdmaSpec};
use crate::AmdgpuHost;

#[derive(Clone, Debug, PartialEq, Eq)]
struct DecodedCopy {
    count: u32,
    src: u64,
    dst: u64,
    followed_by_nop: bool,
}

fn decode_ib(dwords: &[u32]) -> Vec<DecodedCopy> {
    let mut copies = Vec::new();
    let mut idx = 0;
    while idx < dwords.len() {
        if dwords[idx] == 0 {
            idx += 1;
            continue;
        }
        assert_eq!(dwords[idx], 1, "at dword {idx}");
        assert!(idx + 7 <= dwords.len());
        assert_eq!(dwords[idx + 2], 0);
        let count = dwords[idx + 1];
        let src = u64::from(dwords[idx + 3]) | (u64::from(dwords[idx + 4]) << 32);
        let dst = u64::from(dwords[idx + 5]) | (u64::from(dwords[idx + 6]) << 32);
        idx += 7;
        let followed_by_nop = idx < dwords.len() && dwords[idx] == 0;
        if followed_by_nop {
            idx += 1;
        }
        copies.push(DecodedCopy {
            count,
            src,
            dst,
            followed_by_nop,
        });
    }
    copies
}

#[test]
fn ib_encodes_sdma_v3_v4_and_v5_packet_counts_and_alignment() {
    let v3 = SdmaSpec {
        count_minus_one: false,
        max_bytes_per_packet: 0x3f_ffe0,
        nop_between_copies: false,
        ib_size_align: 32,
        ib_region_len: 64 << 10,
    };
    let mut ib = SdmaIb::new(v3);
    ib.push_copy(0x1_0000, 0x2_0000, 0x40_0000).unwrap();
    let dwords = ib.finish().unwrap();
    assert_eq!((dwords.len() * 4) % 32, 0);
    assert_eq!(
        decode_ib(&dwords),
        [
            DecodedCopy {
                count: 0x3f_ffe0,
                src: 0x1_0000,
                dst: 0x2_0000,
                followed_by_nop: false,
            },
            DecodedCopy {
                count: 0x20,
                src: 0x40_ffe0,
                dst: 0x41_ffe0,
                followed_by_nop: true,
            },
        ]
    );

    let v4 = SdmaSpec {
        count_minus_one: true,
        max_bytes_per_packet: 1 << 22,
        nop_between_copies: false,
        ib_size_align: 32,
        ib_region_len: 64 << 10,
    };
    let mut ib = SdmaIb::new(v4);
    ib.push_copy(0x1000, 0x2000, (1 << 22) + 17).unwrap();
    let dwords = ib.finish().unwrap();
    assert_eq!(
        decode_ib(&dwords),
        [
            DecodedCopy {
                count: (1 << 22) - 1,
                src: 0x1000,
                dst: 0x2000,
                followed_by_nop: false,
            },
            DecodedCopy {
                count: 15,
                src: 0x1000 + (1 << 22),
                dst: 0x2000 + (1 << 22),
                followed_by_nop: false,
            },
            DecodedCopy {
                count: 0,
                src: 0x1000 + (1 << 22) + 16,
                dst: 0x2000 + (1 << 22) + 16,
                followed_by_nop: true,
            },
        ]
    );

    let v52 = SdmaSpec {
        count_minus_one: true,
        max_bytes_per_packet: 1 << 30,
        nop_between_copies: false,
        ib_size_align: 64,
        ib_region_len: 64 << 10,
    };
    let mut ib = SdmaIb::new(v52);
    ib.push_copy(0x1001, 0x2002, (1 << 22) + 5).unwrap();
    let dwords = ib.finish().unwrap();
    assert_eq!((dwords.len() * 4) % 64, 0);
    assert_eq!(dwords.len(), 16);
    assert_eq!(
        decode_ib(&dwords),
        [DecodedCopy {
            count: (1 << 22) + 4,
            src: 0x1001,
            dst: 0x2002,
            followed_by_nop: true,
        }]
    );
}

#[test]
fn ib_encodes_sdma_v6_nop_and_v7_packet_header() {
    let v60 = SdmaSpec {
        count_minus_one: true,
        max_bytes_per_packet: 1 << 30,
        nop_between_copies: true,
        ib_size_align: 32,
        ib_region_len: 64 << 10,
    };
    let mut ib = SdmaIb::new(v60);
    ib.push_copy(0x1_0000_0000, 0x2_0000_0000, 10).unwrap();
    let dwords = ib.finish().unwrap();
    assert_eq!(dwords.len(), 16);
    assert_eq!(dwords[7], 0);
    assert_eq!(dwords[15], 0);
    assert_eq!(
        decode_ib(&dwords),
        [
            DecodedCopy {
                count: 7,
                src: 0x1_0000_0000,
                dst: 0x2_0000_0000,
                followed_by_nop: true,
            },
            DecodedCopy {
                count: 1,
                src: 0x1_0000_0008,
                dst: 0x2_0000_0008,
                followed_by_nop: true,
            },
        ]
    );

    let v70 = SdmaSpec {
        count_minus_one: true,
        max_bytes_per_packet: 1 << 30,
        nop_between_copies: false,
        ib_size_align: 32,
        ib_region_len: 64 << 10,
    };
    let mut ib = SdmaIb::new(v70);
    ib.push_copy(0x3_0000_0004, 0x4_0000_0008, 4).unwrap();
    let dwords = ib.finish().unwrap();
    assert_eq!(dwords[0], 1);
    assert_eq!(dwords[1], 3);
    assert_eq!(dwords[2], 0);
    assert_eq!(dwords[3], 4);
    assert_eq!(dwords[4], 3);
    assert_eq!(dwords[5], 8);
    assert_eq!(dwords[6], 4);
    assert_eq!(dwords[7], 0);
}

#[derive(Clone, Copy)]
struct VaMapping {
    handle: u32,
    va: u64,
    offset_in_bo: u64,
    size: u64,
    writable: bool,
}

struct FakeDrm {
    hw_ip: DrmAmdgpuInfoHwIp,
    dev_info: DrmAmdgpuInfoDevice,
    reopen_error: Option<Errno>,
    fail_cs: Option<Errno>,
    fail_wait: Option<Errno>,
    fail_query_reset: Option<Errno>,
    fail_clear_va: Option<Errno>,
    fail_close: Option<Errno>,
    fail_map_va_on_call: Option<(usize, Errno)>,
    reset_flags: u64,
    map_va_calls: usize,
    cs_submissions: usize,
    last_copies: Vec<DecodedCopy>,
    buffers: HashMap<u64, Arc<Mutex<Vec<u8>>>>,
    next_buffer_id: u64,
    session_handles: HashMap<u32, u64>,
    dma_bufs: HashMap<(u64, u64), u64>,
    copy_handles: HashMap<u32, u64>,
    copy_buffer_to_handle: HashMap<u64, u32>,
    next_copy_handle: u32,
    va_mappings: Vec<VaMapping>,
    ctxs: BTreeSet<u32>,
    next_ctx: u32,
    syncobjs: BTreeMap<u32, u64>,
    next_syncobj: u32,
    active_cpu_maps: HashMap<u32, usize>,
    closed_while_mapped: Vec<u32>,
    duplicate_closes: Vec<u32>,
}

impl FakeDrm {
    fn new(major: u32, minor: u32) -> Arc<Mutex<FakeDrm>> {
        Arc::new(Mutex::new(FakeDrm {
            hw_ip: DrmAmdgpuInfoHwIp {
                hw_ip_version_major: major,
                hw_ip_version_minor: minor,
                capabilities_flags: 0,
                ib_start_alignment: 256,
                ib_size_alignment: 4,
                available_rings: 0b10,
                ..Default::default()
            },
            dev_info: DrmAmdgpuInfoDevice {
                virtual_address_offset: 0x0010_0000,
                virtual_address_max: 0x0001_0000_0000,
                virtual_address_alignment: 4096,
                ..Default::default()
            },
            reopen_error: None,
            fail_cs: None,
            fail_wait: None,
            fail_query_reset: None,
            fail_clear_va: None,
            fail_close: None,
            fail_map_va_on_call: None,
            reset_flags: 0,
            map_va_calls: 0,
            cs_submissions: 0,
            last_copies: Vec::new(),
            buffers: HashMap::new(),
            next_buffer_id: 1,
            session_handles: HashMap::new(),
            dma_bufs: HashMap::new(),
            copy_handles: HashMap::new(),
            copy_buffer_to_handle: HashMap::new(),
            next_copy_handle: 100,
            va_mappings: Vec::new(),
            ctxs: BTreeSet::new(),
            next_ctx: 1,
            syncobjs: BTreeMap::new(),
            next_syncobj: 1,
            active_cpu_maps: HashMap::new(),
            closed_while_mapped: Vec::new(),
            duplicate_closes: Vec::new(),
        }))
    }

    fn add_session_object(&mut self, session_handle: u32, data: Vec<u8>) -> ObjectHandle {
        let id = self.next_buffer_id;
        self.next_buffer_id += 1;
        let size = u64::try_from(data.len()).unwrap();
        let prev_buf = self.buffers.insert(id, Arc::new(Mutex::new(data)));
        assert!(prev_buf.is_none());
        let prev_handle = self.session_handles.insert(session_handle, id);
        assert!(prev_handle.is_none());
        ObjectHandle {
            handle: session_handle,
            size,
            vm: None,
        }
    }

    fn alias_session_object(&mut self, existing_handle: u32, alias_handle: u32) -> ObjectHandle {
        let id = *self.session_handles.get(&existing_handle).unwrap();
        let size = u64::try_from(self.buffers[&id].lock().unwrap().len()).unwrap();
        let prev = self.session_handles.insert(alias_handle, id);
        assert!(prev.is_none());
        ObjectHandle {
            handle: alias_handle,
            size,
            vm: None,
        }
    }

    fn object_bytes(&self, session_handle: u32) -> Vec<u8> {
        let id = self.session_handles[&session_handle];
        self.buffers[&id].lock().unwrap().clone()
    }

    fn resolve_va(
        &self,
        bo_handles: &BTreeSet<u32>,
        va: u64,
        len: u64,
        require_write: bool,
    ) -> (Arc<Mutex<Vec<u8>>>, usize) {
        let mapping = self
            .va_mappings
            .iter()
            .find(|m| va >= m.va && va + len <= m.va + m.size)
            .unwrap_or_else(|| panic!("unmapped VA {va:#x}..{:#x}", va + len));
        assert!(
            bo_handles.contains(&mapping.handle),
            "BO handle {} missing from CS BO_HANDLES",
            mapping.handle
        );
        if require_write {
            assert!(
                mapping.writable,
                "write to read-only VA mapping {:#x}",
                mapping.va
            );
        }
        let buffer_id = self.copy_handles[&mapping.handle];
        let bo_offset = usize::try_from(mapping.offset_in_bo + (va - mapping.va)).unwrap();
        (self.buffers[&buffer_id].clone(), bo_offset)
    }
}

struct FakeMapped {
    drm: Arc<Mutex<FakeDrm>>,
    handle: u32,
    buffer: Arc<Mutex<Vec<u8>>>,
}

impl Mapped for FakeMapped {
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), Errno> {
        let data = self.buffer.lock().unwrap();
        out.copy_from_slice(&data[offset..offset + out.len()]);
        Ok(())
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        let mut data = self.buffer.lock().unwrap();
        data[offset..offset + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    fn address(&self, _: usize) -> u64 {
        0
    }
}

impl Drop for FakeMapped {
    fn drop(&mut self) {
        let mut drm = self.drm.lock().unwrap();
        let count = drm.active_cpu_maps.get_mut(&self.handle).unwrap();
        *count -= 1;
        if *count == 0 {
            let removed = drm.active_cpu_maps.remove(&self.handle);
            assert!(removed.is_some());
        }
    }
}

struct FakeSessionNode {
    drm: Arc<Mutex<FakeDrm>>,
}

impl FakeSessionNode {
    fn shared(drm: Arc<Mutex<FakeDrm>>) -> Arc<dyn Node> {
        Arc::new(FakeSessionNode { drm })
    }
}

impl DeviceFile for FakeSessionNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        assert_eq!(cmd, DRM_IOCTL_AMDGPU_INFO);
        // SAFETY: `call` passes a valid `DrmAmdgpuInfo` matching `ioc_size(cmd)`.
        let bytes = unsafe { slice::from_raw_parts_mut(arg.cast::<u8>(), ioc_size(cmd)) };
        let info = DrmAmdgpuInfo::read_from_bytes(bytes).unwrap();
        let drm = self.drm.lock().unwrap();
        let src = match info.query {
            AMDGPU_INFO_HW_IP_INFO => {
                let query_hw =
                    DrmAmdgpuInfoBindgenTy1BindgenTy2::read_from_prefix(info.anon_1.as_bytes())
                        .unwrap()
                        .0;
                assert_eq!(query_hw.type_, AMDGPU_HW_IP_DMA);
                assert_eq!(query_hw.ip_instance, 0);
                drm.hw_ip.as_bytes()
            }
            AMDGPU_INFO_DEV_INFO => drm.dev_info.as_bytes(),
            other => panic!("unexpected INFO query {other}"),
        };
        let len = usize::try_from(info.return_size).unwrap();
        let dst_ptr =
            ptr::with_exposed_provenance_mut::<u8>(usize::try_from(info.return_pointer).unwrap());
        // SAFETY: `query_info` points `return_pointer` at a writable struct of `return_size` bytes.
        let dst = unsafe { slice::from_raw_parts_mut(dst_ptr, len) };
        dst.copy_from_slice(&src[..len]);
        Ok(())
    }
}

impl Node for FakeSessionNode {
    fn map(&self, _: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn handle_to_fd(&self, handle: u32) -> Result<OwnedFd, Errno> {
        let mut drm = self.drm.lock().unwrap();
        let buffer_id = *drm.session_handles.get(&handle).ok_or(Errno::ENOENT)?;
        let left = UnixStream::pair().unwrap().0;
        let owned = OwnedFd::from(left);
        let meta = File::from(owned.try_clone().unwrap()).metadata().unwrap();
        let prev = drm.dma_bufs.insert((meta.dev(), meta.ino()), buffer_id);
        assert!(prev.is_none());
        Ok(owned)
    }

    fn fd_to_handle(&self, _: BorrowedFd<'_>) -> Result<u32, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        let drm = self.drm.lock().unwrap();
        if let Some(errno) = drm.reopen_error {
            return Err(errno);
        }
        Ok(Arc::new(FakeCopyNode {
            drm: self.drm.clone(),
        }))
    }
}

struct FakeCopyNode {
    drm: Arc<Mutex<FakeDrm>>,
}

/// # Safety
///
/// `addr` must point to `count` initialized `T` values whose provenance was exposed.
unsafe fn read_user_structs<T: FromBytes + Copy>(addr: u64, count: usize) -> Vec<T> {
    let ptr = ptr::with_exposed_provenance::<u8>(usize::try_from(addr).unwrap());
    // SAFETY: caller guarantees `addr` points to `count` valid `T` values.
    let raw = unsafe { slice::from_raw_parts(ptr, count * size_of::<T>()) };
    raw.chunks_exact(size_of::<T>())
        .map(|chunk| T::read_from_bytes(chunk).unwrap())
        .collect()
}

fn execute_cs(drm: &mut FakeDrm, bytes: &[u8]) -> Result<(), Errno> {
    if let Some(errno) = drm.fail_cs {
        return Err(errno);
    }
    let cs = DrmAmdgpuCsIn::read_from_bytes(bytes).unwrap();
    assert!(drm.ctxs.contains(&cs.ctx_id));
    assert_eq!(cs.bo_list_handle, 0);
    assert_eq!(cs.num_chunks, 3);

    // SAFETY: `submit_and_wait` passes 3 live chunk pointers.
    let chunk_ptrs = unsafe { read_user_structs::<u64>(cs.chunks, 3) };
    let mut ib_chunk: Option<DrmAmdgpuCsChunkIb> = None;
    let mut bo_handles = BTreeSet::new();
    let mut signal: Option<DrmAmdgpuCsChunkSyncobj> = None;

    for chunk_ptr in chunk_ptrs {
        // SAFETY: each entry points to a live `DrmAmdgpuCsChunk`.
        let chunk = unsafe { read_user_structs::<DrmAmdgpuCsChunk>(chunk_ptr, 1) }[0];
        match chunk.chunk_id {
            AMDGPU_CHUNK_ID_IB => {
                // SAFETY: `AMDGPU_CHUNK_ID_IB` points to one `DrmAmdgpuCsChunkIb`.
                ib_chunk = Some(
                    unsafe { read_user_structs::<DrmAmdgpuCsChunkIb>(chunk.chunk_data, 1) }[0],
                );
            }
            AMDGPU_CHUNK_ID_BO_HANDLES => {
                // SAFETY: `AMDGPU_CHUNK_ID_BO_HANDLES` points to one `DrmAmdgpuBoListIn`.
                let list =
                    unsafe { read_user_structs::<DrmAmdgpuBoListIn>(chunk.chunk_data, 1) }[0];
                assert_eq!(
                    usize::try_from(list.bo_info_size).unwrap(),
                    size_of::<DrmAmdgpuBoListEntry>()
                );
                // SAFETY: `bo_info_ptr` points to `bo_number` entries.
                let entries = unsafe {
                    read_user_structs::<DrmAmdgpuBoListEntry>(
                        list.bo_info_ptr,
                        usize::try_from(list.bo_number).unwrap(),
                    )
                };
                for entry in entries {
                    assert!(drm.copy_handles.contains_key(&entry.bo_handle));
                    assert!(
                        bo_handles.insert(entry.bo_handle),
                        "duplicate BO handle {} in BO_HANDLES",
                        entry.bo_handle
                    );
                }
            }
            AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL => {
                // SAFETY: `AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL` points to one syncobj chunk.
                signal = Some(
                    unsafe { read_user_structs::<DrmAmdgpuCsChunkSyncobj>(chunk.chunk_data, 1) }[0],
                );
            }
            other => panic!("unexpected chunk id {other}"),
        }
    }

    let ib = ib_chunk.unwrap();
    assert_eq!(ib.ip_type, AMDGPU_HW_IP_DMA);
    assert_eq!(ib.ip_instance, 0);
    assert_eq!(ib.ring, drm.hw_ip.available_rings.trailing_zeros());
    let start_align = u64::from(drm.hw_ip.ib_start_alignment);
    let size_align = u64::from(drm.hw_ip.ib_size_alignment);
    assert_eq!(ib.va_start % start_align, 0);
    assert_eq!(u64::from(ib.ib_bytes) % size_align, 0);
    assert!(ib.ib_bytes > 0);

    let (ib_buf, ib_off) = drm.resolve_va(&bo_handles, ib.va_start, u64::from(ib.ib_bytes), false);
    let ib_raw =
        ib_buf.lock().unwrap()[ib_off..ib_off + usize::try_from(ib.ib_bytes).unwrap()].to_vec();
    let (chunks, []) = ib_raw.as_chunks::<4>() else {
        panic!("IB bytes must be a multiple of 4");
    };
    let dwords: Vec<u32> = chunks.iter().copied().map(u32::from_le_bytes).collect();
    let decoded = execute_ib_copies(drm, &bo_handles, &dwords);

    let sig = signal.unwrap();
    let point = drm.syncobjs.get_mut(&sig.handle).unwrap();
    assert!(sig.point > *point);
    *point = sig.point;
    drm.last_copies = decoded;
    drm.cs_submissions += 1;
    Ok(())
}

fn execute_ib_copies(
    drm: &FakeDrm,
    bo_handles: &BTreeSet<u32>,
    dwords: &[u32],
) -> Vec<DecodedCopy> {
    let count_minus_one = drm.hw_ip.hw_ip_version_major >= 4;
    let require_nop = drm.hw_ip.hw_ip_version_major == 6 && drm.hw_ip.hw_ip_version_minor == 0;
    let max_encoded_count = match (drm.hw_ip.hw_ip_version_major, drm.hw_ip.hw_ip_version_minor) {
        (2, _) => 0x1f_ffff,
        (3, _) => 0x3f_ffe0,
        (4, 0..4) | (5, 0..2) => 0x3f_ffff,
        _ => 0x3fff_ffff,
    };
    let decoded = decode_ib(dwords);
    for copy in &decoded {
        assert!(
            copy.count <= max_encoded_count,
            "encoded count {:#x} exceeds hardware limit {:#x} for SDMA {}.{}",
            copy.count,
            max_encoded_count,
            drm.hw_ip.hw_ip_version_major,
            drm.hw_ip.hw_ip_version_minor,
        );
        if !count_minus_one {
            assert!(copy.count > 0, "SDMA v2/v3 copy count must be non-zero");
        }
        if require_nop {
            assert!(copy.followed_by_nop, "SDMA 6.0 requires NOP after copy");
        }
        let byte_len = if count_minus_one {
            u64::from(copy.count) + 1
        } else {
            u64::from(copy.count)
        };
        let (src_buf, src_off) = drm.resolve_va(bo_handles, copy.src, byte_len, false);
        let (dst_buf, dst_off) = drm.resolve_va(bo_handles, copy.dst, byte_len, true);
        let len_usize = usize::try_from(byte_len).unwrap();
        let copied = src_buf.lock().unwrap()[src_off..src_off + len_usize].to_vec();
        dst_buf.lock().unwrap()[dst_off..dst_off + len_usize].copy_from_slice(&copied);
    }
    decoded
}

impl DeviceFile for FakeCopyNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        let mut drm = self.drm.lock().unwrap();
        match cmd {
            DRM_IOCTL_SYNCOBJ_CREATE => {
                // SAFETY: `syncobj::create` passes `&mut DrmSyncobjCreate` via `call`.
                let args = unsafe { &mut *arg.cast::<DrmSyncobjCreate>() };
                let handle = drm.next_syncobj;
                drm.next_syncobj += 1;
                let prev = drm.syncobjs.insert(handle, 0);
                assert!(prev.is_none());
                args.handle = handle;
                Ok(())
            }
            DRM_IOCTL_SYNCOBJ_DESTROY => {
                // SAFETY: `syncobj::destroy` passes `&mut DrmSyncobjDestroy` via `call`.
                let args = unsafe { &*arg.cast::<DrmSyncobjDestroy>() };
                assert!(drm.syncobjs.remove(&args.handle).is_some());
                Ok(())
            }
            DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT => {
                if let Some(errno) = drm.fail_wait {
                    return Err(errno);
                }
                // SAFETY: `syncobj::wait_timeline` passes `&mut DrmSyncobjTimelineWait` via `call`.
                let args = unsafe { &*arg.cast::<DrmSyncobjTimelineWait>() };
                assert_eq!(args.count_handles, 1);
                // SAFETY: `syncobj::wait_timeline` points to one live handle and point.
                let handle = unsafe { read_user_structs::<u32>(args.handles, 1) }[0];
                // SAFETY: `syncobj::wait_timeline` points to one live handle and point.
                let point = unsafe { read_user_structs::<u64>(args.points, 1) }[0];
                assert_eq!(drm.syncobjs.get(&handle).copied(), Some(point));
                Ok(())
            }
            DRM_IOCTL_GEM_CLOSE => {
                if let Some(errno) = drm.fail_close.take() {
                    return Err(errno);
                }
                // SAFETY: `close_handle` passes `&mut DrmGemClose` via `call`.
                let close = unsafe { &*arg.cast::<DrmGemClose>() };
                if drm.active_cpu_maps.contains_key(&close.handle) {
                    drm.closed_while_mapped.push(close.handle);
                }
                if let Some(buffer_id) = drm.copy_handles.remove(&close.handle) {
                    let removed = drm.copy_buffer_to_handle.remove(&buffer_id);
                    assert_eq!(removed, Some(close.handle));
                    Ok(())
                } else {
                    drm.duplicate_closes.push(close.handle);
                    Err(Errno::ENOENT)
                }
            }
            _ => {
                // SAFETY: `call` passes a valid struct buffer matching `ioc_size(cmd)`.
                let bytes = unsafe { slice::from_raw_parts_mut(arg.cast::<u8>(), ioc_size(cmd)) };
                match cmd {
                    DRM_IOCTL_AMDGPU_CTX => handle_ctx_ioctl(&mut drm, bytes),
                    DRM_IOCTL_AMDGPU_GEM_CREATE => {
                        let input = DrmAmdgpuGemCreateIn::read_from_bytes(bytes).unwrap();
                        let handle = drm.next_copy_handle;
                        drm.next_copy_handle += 1;
                        let buffer_id = drm.next_buffer_id;
                        drm.next_buffer_id += 1;
                        let size = usize::try_from(input.bo_size).unwrap();
                        let prev_buf = drm
                            .buffers
                            .insert(buffer_id, Arc::new(Mutex::new(vec![0; size])));
                        assert!(prev_buf.is_none());
                        let prev_handle = drm.copy_handles.insert(handle, buffer_id);
                        assert!(prev_handle.is_none());
                        let prev_rev = drm.copy_buffer_to_handle.insert(buffer_id, handle);
                        assert!(prev_rev.is_none());
                        let out = DrmAmdgpuGemCreateOut { handle, pad: 0 };
                        bytes[..size_of::<DrmAmdgpuGemCreateOut>()].copy_from_slice(out.as_bytes());
                        Ok(())
                    }
                    DRM_IOCTL_AMDGPU_GEM_VA => handle_va_ioctl(&mut drm, bytes),
                    DRM_IOCTL_AMDGPU_CS => execute_cs(&mut drm, bytes),
                    other => panic!("unexpected copy node ioctl {other:#x}"),
                }
            }
        }
    }
}

fn handle_ctx_ioctl(drm: &mut FakeDrm, bytes: &mut [u8]) -> Result<(), Errno> {
    let input = DrmAmdgpuCtxIn::read_from_bytes(bytes).unwrap();
    match input.op {
        AMDGPU_CTX_OP_ALLOC_CTX => {
            let ctx_id = drm.next_ctx;
            drm.next_ctx += 1;
            assert!(drm.ctxs.insert(ctx_id));
            let out = DrmAmdgpuCtxOutBindgenTy1 { ctx_id, pad: 0 };
            bytes[..size_of::<DrmAmdgpuCtxOutBindgenTy1>()].copy_from_slice(out.as_bytes());
            Ok(())
        }
        AMDGPU_CTX_OP_FREE_CTX => {
            assert!(drm.ctxs.remove(&input.ctx_id));
            Ok(())
        }
        AMDGPU_CTX_OP_QUERY_STATE2 => {
            if let Some(errno) = drm.fail_query_reset {
                return Err(errno);
            }
            assert!(drm.ctxs.contains(&input.ctx_id));
            let out = DrmAmdgpuCtxOutBindgenTy2 {
                flags: drm.reset_flags,
                hangs: 0,
                reset_status: 0,
            };
            bytes.copy_from_slice(out.as_bytes());
            Ok(())
        }
        other => panic!("unexpected ctx op {other}"),
    }
}

fn handle_va_ioctl(drm: &mut FakeDrm, bytes: &[u8]) -> Result<(), Errno> {
    let va = DrmAmdgpuGemVa::read_from_bytes(bytes).unwrap();
    match va.operation {
        AMDGPU_VA_OP_MAP => {
            drm.map_va_calls += 1;
            if let Some((target_call, errno)) = drm.fail_map_va_on_call
                && drm.map_va_calls == target_call
            {
                return Err(errno);
            }
            let buffer_id = *drm
                .copy_handles
                .get(&va.handle)
                .unwrap_or_else(|| panic!("unknown BO handle {}", va.handle));
            let bo_size = u64::try_from(drm.buffers[&buffer_id].lock().unwrap().len()).unwrap();
            assert!(va.flags & AMDGPU_VM_PAGE_READABLE != 0);
            assert_eq!(va.va_address % 4096, 0, "va_address not 4 KiB aligned");
            assert_eq!(va.offset_in_bo % 4096, 0, "offset_in_bo not 4 KiB aligned");
            assert_eq!(va.map_size % 4096, 0, "map_size not 4 KiB aligned");
            assert!(va.map_size > 0, "empty VA mapping");
            let bo_end = va.offset_in_bo.checked_add(va.map_size).unwrap();
            assert!(
                bo_end <= bo_size,
                "VA mapping {:#x}..{:#x} exceeds BO size {:#x}",
                va.offset_in_bo,
                bo_end,
                bo_size
            );
            let va_end = va.va_address + va.map_size;
            for existing in &drm.va_mappings {
                let existing_end = existing.va + existing.size;
                assert!(
                    va_end <= existing.va || va.va_address >= existing_end,
                    "overlapping VA map {:#x}..{:#x} vs {:#x}..{:#x}",
                    va.va_address,
                    va_end,
                    existing.va,
                    existing_end
                );
            }
            drm.va_mappings.push(VaMapping {
                handle: va.handle,
                va: va.va_address,
                offset_in_bo: va.offset_in_bo,
                size: va.map_size,
                writable: va.flags & AMDGPU_VM_PAGE_WRITEABLE != 0,
            });
            Ok(())
        }
        AMDGPU_VA_OP_CLEAR => {
            if let Some(errno) = drm.fail_clear_va.take() {
                return Err(errno);
            }
            let before = drm.va_mappings.len();
            drm.va_mappings
                .retain(|m| !(m.va == va.va_address && m.size == va.map_size));
            assert_eq!(drm.va_mappings.len() + 1, before);
            Ok(())
        }
        other => panic!("unexpected VA op {other}"),
    }
}

impl Node for FakeCopyNode {
    fn map(&self, handle: u32, size: u64) -> Result<Arc<dyn Mapped>, Errno> {
        let mut drm = self.drm.lock().unwrap();
        let buffer_id = *drm.copy_handles.get(&handle).ok_or(Errno::ENOENT)?;
        let buffer = drm.buffers[&buffer_id].clone();
        assert_eq!(u64::try_from(buffer.lock().unwrap().len()).unwrap(), size);
        *drm.active_cpu_maps.entry(handle).or_insert(0) += 1;
        Ok(Arc::new(FakeMapped {
            drm: self.drm.clone(),
            handle,
            buffer,
        }))
    }

    fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn handle_to_fd(&self, _: u32) -> Result<OwnedFd, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn fd_to_handle(&self, buffer: BorrowedFd<'_>) -> Result<u32, Errno> {
        let cloned = buffer.try_clone_to_owned().map_err(|_| Errno::EINVAL)?;
        let meta = File::from(cloned).metadata().map_err(|_| Errno::EINVAL)?;
        let mut drm = self.drm.lock().unwrap();
        let buffer_id = *drm
            .dma_bufs
            .get(&(meta.dev(), meta.ino()))
            .ok_or(Errno::EINVAL)?;
        if let Some(&existing) = drm.copy_buffer_to_handle.get(&buffer_id) {
            return Ok(existing);
        }
        let handle = drm.next_copy_handle;
        drm.next_copy_handle += 1;
        let prev = drm.copy_handles.insert(handle, buffer_id);
        assert!(prev.is_none());
        let prev_rev = drm.copy_buffer_to_handle.insert(buffer_id, handle);
        assert!(prev_rev.is_none());
        Ok(handle)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

#[test]
fn multi_part_multi_chunk_write_and_read_and_drop_cleanup() {
    let drm = FakeDrm::new(6, 0);
    let (obj_a, obj_b) = {
        let mut guard = drm.lock().unwrap();
        let a = guard.add_session_object(10, vec![0xAA; (5 << 20) + 4096]);
        let b = guard.add_session_object(20, vec![0xBB; 32 << 10]);
        (a, b)
    };
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();
    assert_eq!(engine.chunk_len(), 4 << 20);
    assert!(engine.takes(&obj_a));
    assert!(!engine.takes(&ObjectHandle {
        vm: Some(SessionVm::OfFile),
        ..obj_a
    }));

    engine
        .write(&[Part {
            object: obj_a,
            offset: 13,
            bytes: &[],
        }])
        .unwrap();
    assert_eq!(drm.lock().unwrap().cs_submissions, 0);

    let big_payload: Vec<u8> = (0..((4 << 20) + 12_345))
        .map(|i| u8::try_from((i * 31 + 7) & 0xff).unwrap())
        .collect();
    let small_payload: Vec<u8> = (0..7777)
        .map(|i| u8::try_from((i * 17 + 3) & 0xff).unwrap())
        .collect();
    let tail_payload = b"unaligned-tail-bytes!".to_vec();

    engine
        .write(&[
            Part {
                object: obj_a,
                offset: 13,
                bytes: &big_payload,
            },
            Part {
                object: obj_b,
                offset: 4099,
                bytes: &small_payload,
            },
            Part {
                object: obj_a,
                offset: (5 << 20) + 100,
                bytes: &tail_payload,
            },
        ])
        .unwrap();
    assert!(
        drm.lock().unwrap().cs_submissions >= 2,
        "payload > 4 MiB must span multiple chunks"
    );

    let mut read_big = vec![0u8; big_payload.len()];
    let mut read_small = vec![0u8; small_payload.len()];
    let mut read_tail = vec![0u8; tail_payload.len()];
    engine
        .read(&mut [
            Part {
                object: obj_a,
                offset: 13,
                bytes: &mut read_big,
            },
            Part {
                object: obj_b,
                offset: 4099,
                bytes: &mut read_small,
            },
            Part {
                object: obj_a,
                offset: (5 << 20) + 100,
                bytes: &mut read_tail,
            },
        ])
        .unwrap();
    assert_eq!(read_big, big_payload);
    assert_eq!(read_small, small_payload);
    assert_eq!(read_tail, tail_payload);

    assert_eq!(&drm.lock().unwrap().object_bytes(10)[..13], &[0xAA; 13]);
    assert_eq!(&drm.lock().unwrap().object_bytes(20)[..4099], &[0xBB; 4099]);

    {
        let guard = drm.lock().unwrap();
        assert_eq!(guard.copy_handles.len(), 1);
        assert_eq!(guard.va_mappings.len(), 1);
        assert_eq!(guard.duplicate_closes, [] as [u32; 0]);
    }

    drop(engine);

    let guard = drm.lock().unwrap();
    assert!(guard.copy_handles.is_empty());
    assert!(guard.va_mappings.is_empty());
    assert!(guard.syncobjs.is_empty());
    assert!(guard.ctxs.is_empty());
    assert!(guard.active_cpu_maps.is_empty());
    assert!(
        guard.closed_while_mapped.is_empty(),
        "staging CPU map must drop before GEM_CLOSE"
    );
    assert_eq!(guard.duplicate_closes, [] as [u32; 0]);
}

#[test]
fn aliased_session_handles_share_one_imported_handle_without_double_close() {
    let drm = FakeDrm::new(5, 2);
    let (obj_first, obj_alias) = {
        let mut guard = drm.lock().unwrap();
        let first = guard.add_session_object(11, vec![0; 16 << 10]);
        let alias = guard.alias_session_object(11, 22);
        (first, alias)
    };
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();

    engine
        .write(&[
            Part {
                object: obj_first,
                offset: 0,
                bytes: b"hello-from-handle-11",
            },
            Part {
                object: obj_alias,
                offset: 8192,
                bytes: b"hello-from-handle-22",
            },
        ])
        .unwrap();

    let mut buf_a = vec![0u8; 20];
    let mut buf_b = vec![0u8; 20];
    engine
        .read(&mut [
            Part {
                object: obj_alias,
                offset: 0,
                bytes: &mut buf_a,
            },
            Part {
                object: obj_first,
                offset: 8192,
                bytes: &mut buf_b,
            },
        ])
        .unwrap();
    assert_eq!(&buf_a, b"hello-from-handle-11");
    assert_eq!(&buf_b, b"hello-from-handle-22");

    let guard = drm.lock().unwrap();
    assert_eq!(guard.duplicate_closes, [] as [u32; 0]);
    assert_eq!(guard.copy_handles.len(), 1);
    assert_eq!(guard.va_mappings.len(), 1);
}

#[test]
fn open_returns_none_for_no_rings_old_sdma_or_unreopenable_node() {
    let drm = FakeDrm::new(5, 2);
    drm.lock().unwrap().hw_ip.available_rings = 0;
    let node = FakeSessionNode::shared(drm);
    assert!(AmdgpuHost.copy_engine(&node).unwrap().is_none());

    let drm = FakeDrm::new(1, 0);
    let node = FakeSessionNode::shared(drm);
    assert!(AmdgpuHost.copy_engine(&node).unwrap().is_none());

    let drm = FakeDrm::new(5, 2);
    drm.lock().unwrap().reopen_error = Some(Errno::EOPNOTSUPP);
    let node = FakeSessionNode::shared(drm);
    assert!(AmdgpuHost.copy_engine(&node).unwrap().is_none());

    let drm = FakeDrm::new(5, 2);
    drm.lock().unwrap().reopen_error = Some(Errno::EACCES);
    let node = FakeSessionNode::shared(drm);
    assert_eq!(
        AmdgpuHost.copy_engine(&node).err(),
        Some(CopyFailure {
            step: "reopen",
            errno: Some(Errno::EACCES),
        })
    );
}

#[test]
fn context_reset_is_reported_and_targets_are_cleaned_up() {
    let drm = FakeDrm::new(5, 2);
    let obj = drm.lock().unwrap().add_session_object(30, vec![0; 4096]);
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();

    drm.lock().unwrap().reset_flags = u64::from(AMDGPU_CTX_QUERY2_FLAGS_RESET);
    let err = engine
        .write(&[Part {
            object: obj,
            offset: 0,
            bytes: b"trigger-reset",
        }])
        .unwrap_err();
    assert_eq!(
        err,
        CopyFailure {
            step: "reset",
            errno: None,
        }
    );

    let guard = drm.lock().unwrap();
    assert_eq!(guard.copy_handles.len(), 1, "imported handle leaked");
    assert_eq!(guard.va_mappings.len(), 1, "target VA leaked");
}

#[test]
fn mid_operation_cs_and_va_map_failures_release_all_imported_targets() {
    let drm = FakeDrm::new(5, 2);
    let (obj_a, obj_b) = {
        let mut guard = drm.lock().unwrap();
        (
            guard.add_session_object(40, vec![0; 4096]),
            guard.add_session_object(41, vec![0; 4096]),
        )
    };
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();

    drm.lock().unwrap().fail_map_va_on_call = Some((3, Errno::ENOMEM));
    let err = engine
        .write(&[
            Part {
                object: obj_a,
                offset: 0,
                bytes: b"abc",
            },
            Part {
                object: obj_b,
                offset: 0,
                bytes: b"def",
            },
        ])
        .unwrap_err();
    assert_eq!(
        err,
        CopyFailure {
            step: "map_va",
            errno: Some(Errno::ENOMEM),
        }
    );
    {
        let guard = drm.lock().unwrap();
        assert_eq!(guard.copy_handles.len(), 1, "imported handles leaked");
        assert_eq!(guard.va_mappings.len(), 1, "obj_a VA leaked");
        assert_eq!(guard.duplicate_closes, [] as [u32; 0]);
    }

    drm.lock().unwrap().fail_map_va_on_call = None;
    drm.lock().unwrap().fail_cs = Some(Errno::EIO);
    let err = engine
        .write(&[Part {
            object: obj_a,
            offset: 0,
            bytes: b"abc",
        }])
        .unwrap_err();
    assert_eq!(
        err,
        CopyFailure {
            step: "submit",
            errno: Some(Errno::EIO),
        }
    );
    let guard = drm.lock().unwrap();
    assert_eq!(guard.copy_handles.len(), 1, "imported handle leaked");
    assert_eq!(guard.va_mappings.len(), 1, "target VA leaked");
    assert_eq!(guard.duplicate_closes, [] as [u32; 0]);
}

#[test]
fn malformed_device_queries_and_out_of_bounds_ranges_fail_cleanly() {
    for mutate in [
        |drm: &mut FakeDrm| drm.hw_ip.ib_start_alignment = 0,
        |drm: &mut FakeDrm| drm.hw_ip.ib_start_alignment = 3,
        |drm: &mut FakeDrm| drm.hw_ip.ib_start_alignment = 300,
        |drm: &mut FakeDrm| drm.hw_ip.ib_size_alignment = 0,
        |drm: &mut FakeDrm| drm.hw_ip.ib_size_alignment = 2,
        |drm: &mut FakeDrm| drm.hw_ip.ib_size_alignment = 3,
        |drm: &mut FakeDrm| drm.hw_ip.ib_size_alignment = 48,
        |drm: &mut FakeDrm| drm.dev_info.virtual_address_alignment = 6000,
        |drm: &mut FakeDrm| {
            drm.dev_info.virtual_address_max = drm.dev_info.virtual_address_offset;
        },
    ] {
        let drm = FakeDrm::new(5, 2);
        mutate(&mut drm.lock().unwrap());
        let node = FakeSessionNode::shared(drm);
        assert_eq!(
            AmdgpuHost.copy_engine(&node).err(),
            Some(CopyFailure {
                step: "query",
                errno: None,
            })
        );
    }

    let drm = FakeDrm::new(3, 0);
    let obj = drm.lock().unwrap().add_session_object(50, vec![0; 4096]);
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();

    assert_eq!(
        engine.write(&[Part {
            object: obj,
            offset: 4090,
            bytes: &[1; 10],
        }]),
        Err(CopyFailure {
            step: "range",
            errno: None,
        })
    );
    assert_eq!(
        engine.write(&[Part {
            object: obj,
            offset: 4097,
            bytes: &[],
        }]),
        Err(CopyFailure {
            step: "range",
            errno: None,
        })
    );
    assert_eq!(drm.lock().unwrap().cs_submissions, 0);

    let payload = b"sdma-v3-roundtrip-bytes";
    engine
        .write(&[Part {
            object: obj,
            offset: 17,
            bytes: payload,
        }])
        .unwrap();
    let mut out = vec![0u8; payload.len()];
    engine
        .read(&mut [Part {
            object: obj,
            offset: 17,
            bytes: &mut out,
        }])
        .unwrap();
    assert_eq!(&out, payload);
}

#[test]
fn sdma_v2_packet_limit_and_roundtrip() {
    let v2 = SdmaSpec {
        count_minus_one: false,
        max_bytes_per_packet: 0x1f_ffff,
        nop_between_copies: false,
        ib_size_align: 4,
        ib_region_len: 64 << 10,
    };
    let mut ib = SdmaIb::new(v2);
    ib.push_copy(0x1001, 0x2002, 0x20_0005).unwrap();
    let dwords = ib.finish().unwrap();
    assert_eq!(
        decode_ib(&dwords),
        [
            DecodedCopy {
                count: 0x1f_ffff,
                src: 0x1001,
                dst: 0x2002,
                followed_by_nop: false,
            },
            DecodedCopy {
                count: 6,
                src: 0x1001 + 0x1f_ffff,
                dst: 0x2002 + 0x1f_ffff,
                followed_by_nop: false,
            },
        ]
    );

    let drm = FakeDrm::new(2, 4);
    let obj = drm
        .lock()
        .unwrap()
        .add_session_object(60, vec![0; (2 << 20) + 8192]);
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();
    assert_eq!(engine.chunk_len(), 2 << 20);

    let payload: Vec<u8> = (0..(2 << 20))
        .map(|i| u8::try_from((i * 19 + 5) & 0xff).unwrap())
        .collect();
    engine
        .write(&[Part {
            object: obj,
            offset: 13,
            bytes: &payload,
        }])
        .unwrap();
    {
        let guard = drm.lock().unwrap();
        assert_eq!(guard.last_copies.len(), 2);
        assert_eq!(guard.last_copies[0].count, 0x1f_ffff);
        assert_eq!(guard.last_copies[1].count, 1);
    }
    let mut out = vec![0u8; payload.len()];
    engine
        .read(&mut [Part {
            object: obj,
            offset: 13,
            bytes: &mut out,
        }])
        .unwrap();
    assert_eq!(out, payload);
}

#[test]
fn sdma_v4_4_packet_limit_and_roundtrip() {
    let v44 = SdmaSpec {
        count_minus_one: true,
        max_bytes_per_packet: 1 << 30,
        nop_between_copies: false,
        ib_size_align: 4,
        ib_region_len: 64 << 10,
    };
    let mut ib = SdmaIb::new(v44);
    ib.push_copy(0x1000, 0x2000, (1 << 30) + 8).unwrap();
    let dwords = ib.finish().unwrap();
    assert_eq!(
        decode_ib(&dwords),
        [
            DecodedCopy {
                count: (1 << 30) - 1,
                src: 0x1000,
                dst: 0x2000,
                followed_by_nop: false,
            },
            DecodedCopy {
                count: 7,
                src: 0x1000 + (1 << 30),
                dst: 0x2000 + (1 << 30),
                followed_by_nop: false,
            },
        ]
    );

    let drm = FakeDrm::new(4, 4);
    drm.lock().unwrap().dev_info.virtual_address_alignment = 8 << 20;
    let obj = drm.lock().unwrap().add_session_object(61, vec![0; 8 << 20]);
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();
    assert_eq!(engine.chunk_len(), 8 << 20);

    let big: Vec<u8> = (0..((4 << 20) + 4096))
        .map(|i| u8::try_from((i * 23 + 11) & 0xff).unwrap())
        .collect();
    engine
        .write(&[Part {
            object: obj,
            offset: 0,
            bytes: &big,
        }])
        .unwrap();
    {
        let guard = drm.lock().unwrap();
        assert_eq!(guard.last_copies.len(), 1);
        assert_eq!(
            guard.last_copies[0].count,
            u32::try_from(big.len() - 1).unwrap()
        );
    }
    let mut big_out = vec![0u8; big.len()];
    engine
        .read(&mut [Part {
            object: obj,
            offset: 0,
            bytes: &mut big_out,
        }])
        .unwrap();
    assert_eq!(big_out, big);
}

#[test]
fn wait_query_reset_unmap_va_and_close_failures_report_exact_steps() {
    let drm = FakeDrm::new(5, 2);
    let obj = drm.lock().unwrap().add_session_object(70, vec![0; 4096]);
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();

    drm.lock().unwrap().fail_wait = Some(Errno::ETIME);
    assert_eq!(
        engine.write(&[Part {
            object: obj,
            offset: 0,
            bytes: b"wait-fail",
        }]),
        Err(CopyFailure {
            step: "wait",
            errno: Some(Errno::ETIME),
        })
    );
    {
        let guard = drm.lock().unwrap();
        assert_eq!(guard.copy_handles.len(), 1);
        assert_eq!(guard.va_mappings.len(), 1);
    }

    drm.lock().unwrap().fail_wait = None;
    drm.lock().unwrap().fail_query_reset = Some(Errno::EIO);
    assert_eq!(
        engine.write(&[Part {
            object: obj,
            offset: 0,
            bytes: b"query-reset-fail",
        }]),
        Err(CopyFailure {
            step: "query_reset",
            errno: Some(Errno::EIO),
        })
    );
    {
        let guard = drm.lock().unwrap();
        assert_eq!(guard.copy_handles.len(), 1);
        assert_eq!(guard.va_mappings.len(), 1);
    }

    let drm = FakeDrm::new(5, 2);
    let obj = drm.lock().unwrap().add_session_object(71, vec![0; 4096]);
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();
    drm.lock().unwrap().fail_clear_va = Some(Errno::EIO);
    assert_eq!(
        engine.write(&[Part {
            object: obj,
            offset: 0,
            bytes: b"unmap-fail",
        }]),
        Err(CopyFailure {
            step: "unmap_va",
            errno: Some(Errno::EIO),
        })
    );
    assert_eq!(drm.lock().unwrap().copy_handles.len(), 1);

    let drm = FakeDrm::new(5, 2);
    let obj = drm.lock().unwrap().add_session_object(72, vec![0; 4096]);
    let node = FakeSessionNode::shared(drm.clone());
    let mut engine = AmdgpuHost.copy_engine(&node).unwrap().unwrap();
    drm.lock().unwrap().fail_close = Some(Errno::EIO);
    assert_eq!(
        engine.write(&[Part {
            object: obj,
            offset: 0,
            bytes: b"close-fail",
        }]),
        Err(CopyFailure {
            step: "close",
            errno: Some(Errno::EIO),
        })
    );
    assert_eq!(drm.lock().unwrap().va_mappings.len(), 1);
}
