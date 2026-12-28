// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The classes of objects that `NV_ESC_RM_ALLOC` allocates for the guest, with their parameters.
//! For a class that takes parameters, the resource manager copies as many bytes as they have
//! unless the pointer to them is null and the class allows that (`rmapiGetClassAllocParamSize` in
//! `src/nvidia/src/kernel/rmapi/resource_desc.c`), so the walk carries that many, or none for a
//! null pointer. The list holds the classes of `src/nvidia/src/kernel/rmapi/resource_list.h` with
//! which a client renders, computes, copies and codes video on its own channels and memory. It holds
//! no class that manages, debugs or profiles the GPU, that drives its displays or buses, or that
//! shares memory outside the client. Only the parameters of `NV01_EVENT_OS_EVENT` name a file, and
//! those of no listed class hold a pointer that the resource manager follows.

use ftlproxy_uapi::narrow_u32;
use ftlproxy_uapi_nvidia::rm::{
    ADA_A, ADA_COMPUTE_A, AMPERE_A, AMPERE_B, AMPERE_CHANNEL_GPFIFO_A, AMPERE_COMPUTE_A,
    AMPERE_COMPUTE_B, AMPERE_DMA_COPY_A, AMPERE_DMA_COPY_B, AMPERE_USERMODE_A, BLACKWELL_A,
    BLACKWELL_B, BLACKWELL_CHANNEL_GPFIFO_A, BLACKWELL_CHANNEL_GPFIFO_B, BLACKWELL_COMPUTE_A,
    BLACKWELL_COMPUTE_B, BLACKWELL_DMA_COPY_A, BLACKWELL_DMA_COPY_B, BLACKWELL_INLINE_TO_MEMORY_A,
    BLACKWELL_USERMODE_A, FERMI_CONTEXT_SHARE_A, FERMI_TWOD_A, FERMI_VASPACE_A,
    GF100_CHANNEL_GPFIFO, GF100_SUBDEVICE_INFOROM, GF100_TIMED_SEMAPHORE_SW, GF100_ZBC_CLEAR,
    HOPPER_A, HOPPER_CHANNEL_GPFIFO_A, HOPPER_COMPUTE_A, HOPPER_DMA_COPY_A, HOPPER_USERMODE_A,
    KEPLER_CHANNEL_GPFIFO_A, KEPLER_CHANNEL_GPFIFO_B, KEPLER_CHANNEL_GROUP_A,
    KEPLER_INLINE_TO_MEMORY_B, MAXWELL_CHANNEL_GPFIFO_A, MAXWELL_DMA_COPY_A, NV_MEMORY_MAPPER,
    NV_SEMAPHORE_SURFACE, NV01_CONTEXT_DMA, NV01_DEVICE_0, NV01_EVENT_OS_EVENT,
    NV01_MEMORY_DEVICELESS, NV01_MEMORY_LOCAL_USER, NV01_MEMORY_SYNCPOINT, NV01_MEMORY_SYSTEM,
    NV01_MEMORY_VIRTUAL, NV01_ROOT, NV01_ROOT_CLIENT, NV01_ROOT_NON_PRIV, NV01_TIMER,
    NV20_SUBDEVICE_0, NV50_DEFERRED_API_CLASS, NV50_MEMORY_VIRTUAL, NVB4B7_VIDEO_ENCODER,
    NVB8B0_VIDEO_DECODER, NVB8D1_VIDEO_NVJPG, NVB8FA_VIDEO_OFA, NVC4B0_VIDEO_DECODER,
    NVC4B7_VIDEO_ENCODER, NVC4D1_VIDEO_NVJPG, NVC6B0_VIDEO_DECODER, NVC6FA_VIDEO_OFA,
    NVC7B0_VIDEO_DECODER, NVC7B7_VIDEO_ENCODER, NVC7FA_VIDEO_OFA, NVC9B0_VIDEO_DECODER,
    NVC9B7_VIDEO_ENCODER, NVC9D1_VIDEO_NVJPG, NVC9FA_VIDEO_OFA, NVCDB0_VIDEO_DECODER,
    NVCDD1_VIDEO_NVJPG, NVCDFA_VIDEO_OFA, NVCEB0_VIDEO_DECODER, NVCEB7_VIDEO_ENCODER,
    NVCED0_VIDEO_NVJPG, NVCEFA_VIDEO_OFA, NVCFB0_VIDEO_DECODER, NVCFB7_VIDEO_ENCODER,
    NVCFD1_VIDEO_NVJPG, NVCFFA_VIDEO_OFA, NVD1B0_VIDEO_DECODER, NVD1B7_VIDEO_ENCODER,
    NVD1FA_VIDEO_OFA, NVENC_SW_SESSION, Nv00deAllocParameters, Nv0080AllocParameters,
    Nv2080AllocParameters, Nv5080AllocParams, NvBspAllocationParameters, NvChannelAllocParams,
    NvChannelGroupAllocationParameters, NvContextDmaAllocationParams,
    NvCtxshareAllocationParameters, NvGrAllocationParameters, NvHopperUsermodeAParams,
    NvMemoryAllocationParams, NvMemoryMapperAllocationParams, NvMemorySyncpointAllocationParams,
    NvMemoryVirtualAllocationParams, NvMsencAllocationParameters, NvNvjpgAllocationParameters,
    NvOfaAllocationParameters, NvSemaphoreSurfaceAllocParameters, NvVaspaceAllocationParameters,
    Nva0bcAllocParameters, Nvb0b5AllocationParameters, Nvhandle, PASCAL_CHANNEL_GPFIFO_A,
    PASCAL_DMA_COPY_A, RM_USER_SHARED_DATA, TURING_A, TURING_CHANNEL_GPFIFO_A, TURING_COMPUTE_A,
    TURING_DMA_COPY_A, TURING_USERMODE_A, VOLTA_CHANNEL_GPFIFO_A, VOLTA_USERMODE_A,
};

/// The parameters of a class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Params {
    /// Bytes of this size, which hold no pointer and no file descriptor.
    Bytes(u32),
    /// The parameters of an event that the resource manager signals through a device file.
    OsEvent,
}

/// The parameters `T`.
const fn params<T>() -> Params {
    Params::Bytes(narrow_u32(size_of::<T>() as u64))
}

/// The parameters of a class that takes none.
const NO_PARAMS: Params = Params::Bytes(0);

/// The classes that the guest may allocate, with their parameters.
pub const CLASSES: [(u32, Params); 96] = [
    // Clients.
    (NV01_ROOT, params::<Nvhandle>()),
    (NV01_ROOT_NON_PRIV, params::<Nvhandle>()),
    (NV01_ROOT_CLIENT, params::<Nvhandle>()),
    // Device, subdevice, timer, and events.
    (NV01_DEVICE_0, params::<Nv0080AllocParameters>()),
    (NV01_EVENT_OS_EVENT, Params::OsEvent),
    (NV20_SUBDEVICE_0, params::<Nv2080AllocParameters>()),
    (NV01_TIMER, NO_PARAMS),
    // Memory, virtual address ranges, context DMA, and synchronization.
    (NV01_MEMORY_SYSTEM, params::<NvMemoryAllocationParams>()),
    (NV01_MEMORY_LOCAL_USER, params::<NvMemoryAllocationParams>()),
    (
        NV01_MEMORY_VIRTUAL,
        params::<NvMemoryVirtualAllocationParams>(),
    ),
    (NV01_MEMORY_DEVICELESS, params::<NvMemoryAllocationParams>()),
    (NV50_MEMORY_VIRTUAL, params::<NvMemoryAllocationParams>()),
    (NV01_CONTEXT_DMA, params::<NvContextDmaAllocationParams>()),
    (NV_MEMORY_MAPPER, params::<NvMemoryMapperAllocationParams>()),
    (
        NV01_MEMORY_SYNCPOINT,
        params::<NvMemorySyncpointAllocationParams>(),
    ),
    (
        NV_SEMAPHORE_SURFACE,
        params::<NvSemaphoreSurfaceAllocParameters>(),
    ),
    (RM_USER_SHARED_DATA, params::<Nv00deAllocParameters>()),
    // Address spaces, channel groups, GPFIFO channels, and usermode doorbells.
    (FERMI_VASPACE_A, params::<NvVaspaceAllocationParameters>()),
    (
        FERMI_CONTEXT_SHARE_A,
        params::<NvCtxshareAllocationParameters>(),
    ),
    (
        KEPLER_CHANNEL_GROUP_A,
        params::<NvChannelGroupAllocationParameters>(),
    ),
    (GF100_CHANNEL_GPFIFO, params::<NvChannelAllocParams>()),
    (KEPLER_CHANNEL_GPFIFO_A, params::<NvChannelAllocParams>()),
    (KEPLER_CHANNEL_GPFIFO_B, params::<NvChannelAllocParams>()),
    (MAXWELL_CHANNEL_GPFIFO_A, params::<NvChannelAllocParams>()),
    (PASCAL_CHANNEL_GPFIFO_A, params::<NvChannelAllocParams>()),
    (VOLTA_CHANNEL_GPFIFO_A, params::<NvChannelAllocParams>()),
    (TURING_CHANNEL_GPFIFO_A, params::<NvChannelAllocParams>()),
    (AMPERE_CHANNEL_GPFIFO_A, params::<NvChannelAllocParams>()),
    (HOPPER_CHANNEL_GPFIFO_A, params::<NvChannelAllocParams>()),
    (BLACKWELL_CHANNEL_GPFIFO_A, params::<NvChannelAllocParams>()),
    (BLACKWELL_CHANNEL_GPFIFO_B, params::<NvChannelAllocParams>()),
    (VOLTA_USERMODE_A, NO_PARAMS),
    (TURING_USERMODE_A, NO_PARAMS),
    (AMPERE_USERMODE_A, NO_PARAMS),
    (HOPPER_USERMODE_A, params::<NvHopperUsermodeAParams>()),
    (BLACKWELL_USERMODE_A, params::<NvHopperUsermodeAParams>()),
    // Graphics, compute, 2D, inline-to-memory, and software channel objects.
    (FERMI_TWOD_A, params::<NvGrAllocationParameters>()),
    (
        KEPLER_INLINE_TO_MEMORY_B,
        params::<NvGrAllocationParameters>(),
    ),
    (
        BLACKWELL_INLINE_TO_MEMORY_A,
        params::<NvGrAllocationParameters>(),
    ),
    (TURING_A, params::<NvGrAllocationParameters>()),
    (TURING_COMPUTE_A, params::<NvGrAllocationParameters>()),
    (AMPERE_A, params::<NvGrAllocationParameters>()),
    (AMPERE_B, params::<NvGrAllocationParameters>()),
    (AMPERE_COMPUTE_A, params::<NvGrAllocationParameters>()),
    (AMPERE_COMPUTE_B, params::<NvGrAllocationParameters>()),
    (ADA_A, params::<NvGrAllocationParameters>()),
    (ADA_COMPUTE_A, params::<NvGrAllocationParameters>()),
    (HOPPER_A, params::<NvGrAllocationParameters>()),
    (HOPPER_COMPUTE_A, params::<NvGrAllocationParameters>()),
    (BLACKWELL_A, params::<NvGrAllocationParameters>()),
    (BLACKWELL_B, params::<NvGrAllocationParameters>()),
    (BLACKWELL_COMPUTE_A, params::<NvGrAllocationParameters>()),
    (BLACKWELL_COMPUTE_B, params::<NvGrAllocationParameters>()),
    (GF100_TIMED_SEMAPHORE_SW, NO_PARAMS),
    (NV50_DEFERRED_API_CLASS, params::<Nv5080AllocParams>()),
    // Copy engines.
    (MAXWELL_DMA_COPY_A, params::<Nvb0b5AllocationParameters>()),
    (PASCAL_DMA_COPY_A, params::<Nvb0b5AllocationParameters>()),
    (TURING_DMA_COPY_A, params::<Nvb0b5AllocationParameters>()),
    (AMPERE_DMA_COPY_A, params::<Nvb0b5AllocationParameters>()),
    (AMPERE_DMA_COPY_B, params::<Nvb0b5AllocationParameters>()),
    (HOPPER_DMA_COPY_A, params::<Nvb0b5AllocationParameters>()),
    (BLACKWELL_DMA_COPY_A, params::<Nvb0b5AllocationParameters>()),
    (BLACKWELL_DMA_COPY_B, params::<Nvb0b5AllocationParameters>()),
    // Video decoders (NVDEC).
    (NVB8B0_VIDEO_DECODER, params::<NvBspAllocationParameters>()),
    (NVC4B0_VIDEO_DECODER, params::<NvBspAllocationParameters>()),
    (NVC6B0_VIDEO_DECODER, params::<NvBspAllocationParameters>()),
    (NVC7B0_VIDEO_DECODER, params::<NvBspAllocationParameters>()),
    (NVC9B0_VIDEO_DECODER, params::<NvBspAllocationParameters>()),
    (NVCDB0_VIDEO_DECODER, params::<NvBspAllocationParameters>()),
    (NVCEB0_VIDEO_DECODER, params::<NvBspAllocationParameters>()),
    (NVCFB0_VIDEO_DECODER, params::<NvBspAllocationParameters>()),
    (NVD1B0_VIDEO_DECODER, params::<NvBspAllocationParameters>()),
    // JPEG decoders (NVJPG).
    (NVB8D1_VIDEO_NVJPG, params::<NvNvjpgAllocationParameters>()),
    (NVC4D1_VIDEO_NVJPG, params::<NvNvjpgAllocationParameters>()),
    (NVC9D1_VIDEO_NVJPG, params::<NvNvjpgAllocationParameters>()),
    (NVCDD1_VIDEO_NVJPG, params::<NvNvjpgAllocationParameters>()),
    (NVCED0_VIDEO_NVJPG, params::<NvNvjpgAllocationParameters>()),
    (NVCFD1_VIDEO_NVJPG, params::<NvNvjpgAllocationParameters>()),
    // Optical flow accelerators (OFA).
    (NVB8FA_VIDEO_OFA, params::<NvOfaAllocationParameters>()),
    (NVC6FA_VIDEO_OFA, params::<NvOfaAllocationParameters>()),
    (NVC7FA_VIDEO_OFA, params::<NvOfaAllocationParameters>()),
    (NVC9FA_VIDEO_OFA, params::<NvOfaAllocationParameters>()),
    (NVCDFA_VIDEO_OFA, params::<NvOfaAllocationParameters>()),
    (NVCEFA_VIDEO_OFA, params::<NvOfaAllocationParameters>()),
    (NVCFFA_VIDEO_OFA, params::<NvOfaAllocationParameters>()),
    (NVD1FA_VIDEO_OFA, params::<NvOfaAllocationParameters>()),
    // Video encoders (NVENC) and software sessions.
    (
        NVB4B7_VIDEO_ENCODER,
        params::<NvMsencAllocationParameters>(),
    ),
    (
        NVC4B7_VIDEO_ENCODER,
        params::<NvMsencAllocationParameters>(),
    ),
    (
        NVC7B7_VIDEO_ENCODER,
        params::<NvMsencAllocationParameters>(),
    ),
    (
        NVC9B7_VIDEO_ENCODER,
        params::<NvMsencAllocationParameters>(),
    ),
    (
        NVCEB7_VIDEO_ENCODER,
        params::<NvMsencAllocationParameters>(),
    ),
    (
        NVCFB7_VIDEO_ENCODER,
        params::<NvMsencAllocationParameters>(),
    ),
    (
        NVD1B7_VIDEO_ENCODER,
        params::<NvMsencAllocationParameters>(),
    ),
    (NVENC_SW_SESSION, params::<Nva0bcAllocParameters>()),
    // Information ROM and zero-bandwidth clears.
    (GF100_SUBDEVICE_INFOROM, NO_PARAMS),
    (GF100_ZBC_CLEAR, NO_PARAMS),
];

/// The parameters of the class `class`, if the guest may allocate it.
#[must_use]
pub fn class_params(class: u32) -> Option<Params> {
    CLASSES
        .iter()
        .find_map(|&(listed, params)| (listed == class).then_some(params))
}
