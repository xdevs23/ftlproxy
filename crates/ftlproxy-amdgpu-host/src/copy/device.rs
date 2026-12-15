// SPDX-License-Identifier: GPL-3.0-only

use std::ptr;
use std::sync::Arc;

use ftlproxy_host_driver::{Mapped, Node, call, page_size, syncobj};
use ftlproxy_uapi::drm::{DRM_IOCTL_GEM_CLOSE, DrmGemClose};
use ftlproxy_uapi::narrow_u32;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_CTX_OP_ALLOC_CTX, AMDGPU_CTX_OP_FREE_CTX, AMDGPU_CTX_OP_QUERY_STATE2,
    AMDGPU_CTX_PRIORITY_NORMAL, AMDGPU_CTX_QUERY2_FLAGS_GUILTY, AMDGPU_CTX_QUERY2_FLAGS_RESET,
    AMDGPU_CTX_QUERY2_FLAGS_VRAMLOST, AMDGPU_GEM_CREATE_CPU_ACCESS_REQUIRED, AMDGPU_GEM_DOMAIN_GTT,
    AMDGPU_HW_IP_DMA, AMDGPU_INFO_DEV_INFO, AMDGPU_INFO_HW_IP_INFO, AMDGPU_VA_OP_CLEAR,
    AMDGPU_VA_OP_MAP, AMDGPU_VM_PAGE_READABLE, AMDGPU_VM_PAGE_WRITEABLE, DRM_IOCTL_AMDGPU_CTX,
    DRM_IOCTL_AMDGPU_GEM_CREATE, DRM_IOCTL_AMDGPU_GEM_VA, DRM_IOCTL_AMDGPU_INFO, DrmAmdgpuCtx,
    DrmAmdgpuCtxIn, DrmAmdgpuCtxOutBindgenTy1, DrmAmdgpuCtxOutBindgenTy2, DrmAmdgpuGemCreate,
    DrmAmdgpuGemCreateIn, DrmAmdgpuGemCreateOut, DrmAmdgpuGemVa, DrmAmdgpuInfo,
    DrmAmdgpuInfoBindgenTy1, DrmAmdgpuInfoBindgenTy1BindgenTy2, DrmAmdgpuInfoDevice,
    DrmAmdgpuInfoHwIp,
};
use ftlproxy_wire::Errno;
use zerocopy::{FromBytes, IntoBytes};

use super::CopyError;
use super::ib::{COPY_LINEAR_DWORDS, SdmaSpec};

const DWORD_BYTES: u32 = u32::BITS / u8::BITS;
// Linux `drivers/gpu/drm/amd/amdgpu/sdma_v4_0.c` (`sdma_v4_0_buffer_funcs.copy_max_bytes`),
// checked 2026-12-15: 22-bit single-packet copy limit shared by SDMA v4.0..v4.3 and v5.0..v5.1.
const SDMA_V4_COPY_MAX_BYTES: u64 = 1 << 22;

const RESET_FLAGS: u64 = (AMDGPU_CTX_QUERY2_FLAGS_RESET
    | AMDGPU_CTX_QUERY2_FLAGS_GUILTY
    | AMDGPU_CTX_QUERY2_FLAGS_VRAMLOST) as u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VaLayout {
    pub(super) va_align: u64,
    pub(super) va_max: u64,
    pub(super) staging_va: u64,
    pub(super) staging_data_len: u64,
    pub(super) bo_size: u64,
    pub(super) objects_va: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SdmaDevice {
    pub(super) ring: u32,
    pub(super) spec: SdmaSpec,
    pub(super) layout: VaLayout,
}

pub(super) fn query_sdma_device(node: &dyn Node) -> Result<Option<SdmaDevice>, CopyError> {
    let hw_ip: DrmAmdgpuInfoHwIp =
        query_info(node, AMDGPU_INFO_HW_IP_INFO, Some((AMDGPU_HW_IP_DMA, 0)))?;
    if hw_ip.available_rings == 0 || hw_ip.hw_ip_version_major < 2 {
        return Ok(None);
    }

    if !hw_ip.ib_start_alignment.is_power_of_two() {
        return Err(CopyError::MalformedQuery);
    }
    if !hw_ip.ib_size_alignment.is_power_of_two() || hw_ip.ib_size_alignment < DWORD_BYTES {
        return Err(CopyError::MalformedQuery);
    }
    let ib_start_align = u64::from(hw_ip.ib_start_alignment);
    let ib_size_align = u64::from(hw_ip.ib_size_alignment);

    let dev_info: DrmAmdgpuInfoDevice = query_info(node, AMDGPU_INFO_DEV_INFO, None)?;
    if dev_info.virtual_address_alignment != 0
        && !dev_info.virtual_address_alignment.is_power_of_two()
    {
        return Err(CopyError::MalformedQuery);
    }
    let page_bytes = page_size().get();
    let va_align = u64::from(dev_info.virtual_address_alignment).max(page_bytes);
    if !va_align.is_power_of_two() {
        return Err(CopyError::MalformedQuery);
    }
    let va_min = dev_info.virtual_address_offset;
    let va_max = dev_info.virtual_address_max;
    if va_max <= va_min {
        return Err(CopyError::MalformedQuery);
    }

    let major = hw_ip.hw_ip_version_major;
    let minor = hw_ip.hw_ip_version_minor;
    // Linux `drivers/gpu/drm/amd/amdgpu/` (`copy_max_bytes` for each SDMA IP block version),
    // checked 2026-12-15:
    // - SDMA v2 (`sdma_v2_4.c`): 0x1fffff bytes with raw byte count.
    // - SDMA v3 (`sdma_v3_0.c`): 0x3fffe0 bytes with raw byte count.
    // - SDMA v4.0..v4.3 (`sdma_v4_0.c`) and v5.0..v5.1 (`sdma_v5_0.c`): 22-bit `count - 1`
    //   (1 << 22 bytes).
    // - SDMA v4.4+ (`sdma_v4_4_2.c` / `sdma_v4_4_buffer_funcs`), v5.2+ (`sdma_v5_2.c`),
    //   v6 (`sdma_v6_0.c`), and v7 (`sdma_v7_0.c`): 30-bit `count - 1` (1 << 30 bytes).
    // Unknown future SDMA majors fall back to CPU copies.
    let max_bytes_per_packet = match (major, minor) {
        (2, _) => 0x1f_ffff,
        (3, _) => 0x3f_ffe0,
        (4, 0..4) | (5, 0..2) => SDMA_V4_COPY_MAX_BYTES,
        (4, 4..) | (5, 2..) | (6 | 7, _) => 1 << 30,
        _ => return Ok(None),
    };

    let bo_align = va_align.max(ib_start_align);
    let staging_data_len = max_bytes_per_packet
        .min(SDMA_V4_COPY_MAX_BYTES)
        .checked_next_multiple_of(bo_align)
        .ok_or(CopyError::MalformedQuery)?;
    let max_packet_dwords = u64::try_from(COPY_LINEAR_DWORDS)
        .ok()
        .and_then(|dwords| dwords.checked_add(1))
        .ok_or(CopyError::MalformedQuery)?;
    let min_packets = (staging_data_len / page_bytes)
        .max(staging_data_len.div_ceil(max_bytes_per_packet))
        .checked_add(1)
        .ok_or(CopyError::MalformedQuery)?;
    let ib_region_len = min_packets
        .checked_mul(max_packet_dwords)
        .and_then(|dwords| dwords.checked_mul(u64::from(DWORD_BYTES)))
        .and_then(|bytes| bytes.checked_next_multiple_of(bo_align.max(ib_size_align)))
        .ok_or(CopyError::MalformedQuery)?;
    if ib_region_len > u64::from(u32::MAX) {
        return Err(CopyError::MalformedQuery);
    }
    let bo_size = staging_data_len
        .checked_add(ib_region_len)
        .ok_or(CopyError::MalformedQuery)?;
    let staging_va = va_min
        .checked_next_multiple_of(bo_align)
        .ok_or(CopyError::MalformedQuery)?;
    let staging_end = staging_va
        .checked_add(bo_size)
        .ok_or(CopyError::MalformedQuery)?;
    if staging_end > va_max {
        return Err(CopyError::MalformedQuery);
    }
    let objects_va = staging_end
        .checked_next_multiple_of(va_align)
        .ok_or(CopyError::MalformedQuery)?;
    if objects_va > va_max {
        return Err(CopyError::MalformedQuery);
    }

    let spec = SdmaSpec {
        count_minus_one: major >= 4,
        max_bytes_per_packet,
        // Mesa `src/amd/common/ac_cmdbuf_sdma.c`, checked 2026-12-15: SDMA 6.0 requires a NOP
        // packet between linear copies to avoid GTT-destination hangs.
        nop_between_copies: major == 6 && minor == 0,
        ib_size_align,
        ib_region_len,
    };

    Ok(Some(SdmaDevice {
        ring: hw_ip.available_rings.trailing_zeros(),
        spec,
        layout: VaLayout {
            va_align,
            va_max,
            staging_va,
            staging_data_len,
            bo_size,
            objects_va,
        },
    }))
}

fn query_info<T: Default + FromBytes + IntoBytes>(
    node: &dyn Node,
    query: u32,
    hw_ip: Option<(u32, u32)>,
) -> Result<T, CopyError> {
    let mut out = T::default();
    let return_size = const { narrow_u32(size_of::<T>() as u64) };
    let mut info = DrmAmdgpuInfo {
        return_pointer: ptr::from_mut(&mut out).expose_provenance() as u64,
        return_size,
        query,
        anon_1: DrmAmdgpuInfoBindgenTy1::default(),
    };
    if let Some((ip_type, ip_instance)) = hw_ip {
        let query_hw_ip = DrmAmdgpuInfoBindgenTy1BindgenTy2 {
            type_: ip_type,
            ip_instance,
        };
        info.anon_1.as_mut_bytes()[..size_of::<DrmAmdgpuInfoBindgenTy1BindgenTy2>()]
            .copy_from_slice(query_hw_ip.as_bytes());
    }
    // SAFETY: `DRM_IOCTL_AMDGPU_INFO` is the only way to query amdgpu device and IP metadata.
    // `info.return_pointer` points to `out` with `return_size == size_of::<T>()`, which stays
    // valid and exclusively owned for the entire duration of the ioctl.
    unsafe { call(node, DRM_IOCTL_AMDGPU_INFO, &mut info) }.map_err(CopyError::Query)?;
    Ok(out)
}

pub(super) struct CopyCtx {
    node: Arc<dyn Node>,
    pub(super) id: u32,
}

impl CopyCtx {
    pub(super) fn new(node: &Arc<dyn Node>) -> Result<CopyCtx, CopyError> {
        let mut ctx = DrmAmdgpuCtx::default();
        let input: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut ctx);
        *input = DrmAmdgpuCtxIn {
            op: AMDGPU_CTX_OP_ALLOC_CTX,
            flags: 0,
            ctx_id: 0,
            priority: AMDGPU_CTX_PRIORITY_NORMAL.cast_signed(),
        };
        // SAFETY: `DRM_IOCTL_AMDGPU_CTX` is the only way to allocate an amdgpu GPU context, and
        // `DrmAmdgpuCtxIn` contains only scalar fields so the kernel follows no pointer.
        unsafe { call(&**node, DRM_IOCTL_AMDGPU_CTX, &mut ctx) }.map_err(CopyError::CreateCtx)?;
        let out: &DrmAmdgpuCtxOutBindgenTy1 = zerocopy::transmute_ref!(&ctx.bindgen_union_field[0]);
        Ok(CopyCtx {
            node: node.clone(),
            id: out.ctx_id,
        })
    }

    pub(super) fn query_reset(&self) -> Result<(), CopyError> {
        let mut ctx = DrmAmdgpuCtx::default();
        let input: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut ctx);
        *input = DrmAmdgpuCtxIn {
            op: AMDGPU_CTX_OP_QUERY_STATE2,
            flags: 0,
            ctx_id: self.id,
            priority: 0,
        };
        // SAFETY: as in `CopyCtx::new`, `DrmAmdgpuCtxIn` carries only scalar fields.
        unsafe { call(&*self.node, DRM_IOCTL_AMDGPU_CTX, &mut ctx) }
            .map_err(CopyError::QueryReset)?;
        let state: &DrmAmdgpuCtxOutBindgenTy2 = zerocopy::transmute_ref!(&ctx);
        if state.flags & RESET_FLAGS != 0 {
            return Err(CopyError::Reset);
        }
        Ok(())
    }
}

impl Drop for CopyCtx {
    fn drop(&mut self) {
        let mut ctx = DrmAmdgpuCtx::default();
        let input: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(&mut ctx);
        *input = DrmAmdgpuCtxIn {
            op: AMDGPU_CTX_OP_FREE_CTX,
            flags: 0,
            ctx_id: self.id,
            priority: 0,
        };
        // SAFETY: as in `CopyCtx::new`, `DrmAmdgpuCtxIn` carries only scalar fields.
        let _gone = unsafe { call(&*self.node, DRM_IOCTL_AMDGPU_CTX, &mut ctx) };
    }
}

pub(super) struct Timeline {
    node: Arc<dyn Node>,
    pub(super) handle: u32,
}

impl Timeline {
    pub(super) fn new(node: &Arc<dyn Node>) -> Result<Timeline, CopyError> {
        let handle = syncobj::create(&**node, false).map_err(CopyError::CreateTimeline)?;
        Ok(Timeline {
            node: node.clone(),
            handle,
        })
    }
}

impl Drop for Timeline {
    fn drop(&mut self) {
        let _gone = syncobj::destroy(&*self.node, self.handle);
    }
}

struct OwnedStagingGem {
    node: Arc<dyn Node>,
    handle: u32,
    va_span: Option<(u64, u64)>,
}

impl Drop for OwnedStagingGem {
    fn drop(&mut self) {
        if let Some((va, size)) = self.va_span {
            let _gone = clear_va(&*self.node, va, size);
        }
        let _gone = close_handle(&*self.node, self.handle);
    }
}

pub(super) struct StagingBo {
    mapped: Arc<dyn Mapped>,
    gem: OwnedStagingGem,
}

impl StagingBo {
    pub(super) fn new(node: &Arc<dyn Node>, layout: VaLayout) -> Result<StagingBo, CopyError> {
        let mut create = DrmAmdgpuGemCreate::default();
        let input: &mut DrmAmdgpuGemCreateIn = zerocopy::transmute_mut!(&mut create);
        *input = DrmAmdgpuGemCreateIn {
            bo_size: layout.bo_size,
            alignment: layout.va_align,
            domains: u64::from(AMDGPU_GEM_DOMAIN_GTT),
            domain_flags: u64::from(AMDGPU_GEM_CREATE_CPU_ACCESS_REQUIRED),
        };
        // SAFETY: `DRM_IOCTL_AMDGPU_GEM_CREATE` is the only way to allocate a GTT staging buffer,
        // and `DrmAmdgpuGemCreateIn` carries only scalar fields so the kernel follows no pointer.
        unsafe { call(&**node, DRM_IOCTL_AMDGPU_GEM_CREATE, &mut create) }
            .map_err(CopyError::CreateStaging)?;
        let out: &DrmAmdgpuGemCreateOut = zerocopy::transmute_ref!(&create.bindgen_union_field[0]);
        let mut gem = OwnedStagingGem {
            node: node.clone(),
            handle: out.handle,
            va_span: None,
        };
        let mapped = node
            .map(gem.handle, layout.bo_size)
            .map_err(CopyError::MapStaging)?;
        map_va(
            &**node,
            gem.handle,
            layout.staging_va,
            0,
            layout.bo_size,
            true,
        )
        .map_err(CopyError::MapVa)?;
        gem.va_span = Some((layout.staging_va, layout.bo_size));
        Ok(StagingBo { mapped, gem })
    }

    pub(super) fn handle(&self) -> u32 {
        self.gem.handle
    }

    pub(super) fn mapped(&self) -> &dyn Mapped {
        &*self.mapped
    }
}

pub(super) fn map_va(
    node: &dyn Node,
    handle: u32,
    va_address: u64,
    offset_in_bo: u64,
    map_size: u64,
    writable: bool,
) -> Result<(), Errno> {
    let mut va = DrmAmdgpuGemVa {
        handle,
        operation: AMDGPU_VA_OP_MAP,
        flags: AMDGPU_VM_PAGE_READABLE
            | if writable {
                AMDGPU_VM_PAGE_WRITEABLE
            } else {
                0
            },
        va_address,
        offset_in_bo,
        map_size,
        ..Default::default()
    };
    // SAFETY: `DRM_IOCTL_AMDGPU_GEM_VA` carries only scalar fields when `num_syncobj_handles == 0`
    // and `input_fence_syncobj_handles == 0`, so the kernel follows no pointer.
    unsafe { call(node, DRM_IOCTL_AMDGPU_GEM_VA, &mut va) }
}

pub(super) fn clear_va(node: &dyn Node, va_address: u64, map_size: u64) -> Result<(), Errno> {
    let mut va = DrmAmdgpuGemVa {
        handle: 0,
        operation: AMDGPU_VA_OP_CLEAR,
        flags: 0,
        va_address,
        offset_in_bo: 0,
        map_size,
        ..Default::default()
    };
    // SAFETY: as in `map_va`, no pointer fields are used.
    unsafe { call(node, DRM_IOCTL_AMDGPU_GEM_VA, &mut va) }
}

pub(super) fn close_handle(node: &dyn Node, handle: u32) -> Result<(), Errno> {
    let mut close = DrmGemClose { handle, pad: 0 };
    // SAFETY: `DRM_IOCTL_GEM_CLOSE` takes only a handle and zero padding, so the kernel follows no
    // pointer.
    unsafe { call(node, DRM_IOCTL_GEM_CLOSE, &mut close) }
}
