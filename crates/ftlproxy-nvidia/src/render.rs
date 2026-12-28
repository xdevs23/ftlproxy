// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The ioctls of the render node of nvidia-drm, after `kernel-open/nvidia-drm/nvidia-drm-drv.c`.
//!
//! GEM-allocating, fence, and dma-buf ioctls that require object-handle tracking, dma-buf,
//! `sync_file`, or guest-VA bridging are not forwarded (`GEM_ALLOC_NVKMS_MEMORY`,
//! `GEM_IDENTIFY_OBJECT`, `GEM_PRIME_FENCE_ATTACH`, `SEMSURF_FENCE_CTX_CREATE`,
//! `SEMSURF_FENCE_ATTACH`, `GEM_IMPORT_NVKMS_MEMORY`, `GEM_EXPORT_NVKMS_MEMORY`,
//! `GEM_EXPORT_DMABUF_MEMORY`, `PRIME_FENCE_CONTEXT_CREATE`, `SEMSURF_FENCE_CREATE`,
//! `SEMSURF_FENCE_WAIT`, and `GEM_IMPORT_USERSPACE_MEMORY`). `GEM_MAP_OFFSET` stays
//! host-internal. The ioctls of the displays of the host do not cross either: the CRC32s of its
//! CRTCs, the ids of its connectors, the modesetting capabilities of a client, and the grants of
//! modeset permissions.

use ftlproxy_core::walk::{DeviceFact, Visitor, Walk};
use ftlproxy_uapi_nvidia::{DrmNvidiaGetDevInfoParams, DrmNvidiaGetDrmFileUniqueIdParams};

/// `GET_DEV_INFO`, whose fields the kernel writes. `primary_index` is the index of the card of the
/// device, which the guest has for its own.
pub(crate) struct GetDevInfo;

impl Walk for GetDevInfo {
    type Struct = DrmNvidiaGetDevInfoParams;

    fn walk<V: Visitor>(s: &mut DrmNvidiaGetDevInfoParams, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.gpu_id)?;
        v.scalar(&mut s.mig_device)?;
        v.device_fact(&mut s.primary_index, DeviceFact::PrimaryIndex)?;
        v.scalar(&mut s.supports_alloc)?;
        v.scalar(&mut s.generic_page_kind)?;
        v.scalar(&mut s.page_kind_generation)?;
        v.scalar(&mut s.sector_layout)?;
        v.scalar(&mut s.supports_sync_fd)?;
        v.scalar(&mut s.supports_semsurf)
    }
}

/// `FENCE_SUPPORTED` and `DMABUF_SUPPORTED`, which take no argument and succeed when the device
/// supports the feature.
pub(crate) struct Supported;

impl Walk for Supported {
    type Struct = ();

    fn walk<V: Visitor>(&mut (): &mut (), _: &mut V) -> Result<(), V::Error> {
        Ok(())
    }
}

/// `GET_DRM_FILE_UNIQUE_ID`, which writes a unique identifier for the open DRM file.
pub(crate) struct GetDrmFileUniqueId;

impl Walk for GetDrmFileUniqueId {
    type Struct = DrmNvidiaGetDrmFileUniqueIdParams;

    fn walk<V: Visitor>(
        s: &mut DrmNvidiaGetDrmFileUniqueIdParams,
        v: &mut V,
    ) -> Result<(), V::Error> {
        v.scalar(&mut s.id)
    }
}
