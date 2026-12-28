// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The commands of the escapes of the resource manager. A command is `_IOWR` of
//! [`NV_IOCTL_MAGIC`], the number of the escape and the size of its parameters, as userspace builds
//! it and `nvidia_ioctl` in `kernel-open/nvidia/nv.c` of nvidia-open 595.112.07 reads it, checked on
//! 2026-12-18. An escape whose parameters are an array takes a command per length; its constant
//! here is the command of one element.

use ftlproxy_uapi::iowr;

use crate::rm::{
    NV_ESC_ALLOC_OS_EVENT, NV_ESC_ATTACH_GPUS_TO_FD, NV_ESC_CARD_INFO, NV_ESC_CHECK_VERSION_STR,
    NV_ESC_FREE_OS_EVENT, NV_ESC_QUERY_DEVICE_INTR, NV_ESC_REGISTER_FD, NV_ESC_RM_ALLOC,
    NV_ESC_RM_ALLOC_CONTEXT_DMA2, NV_ESC_RM_ALLOC_MEMORY, NV_ESC_RM_ALLOC_OBJECT,
    NV_ESC_RM_BIND_CONTEXT_DMA, NV_ESC_RM_CONTROL, NV_ESC_RM_DUP_OBJECT, NV_ESC_RM_FREE,
    NV_ESC_RM_GET_EVENT_DATA, NV_ESC_RM_IDLE_CHANNELS, NV_ESC_RM_MAP_MEMORY,
    NV_ESC_RM_MAP_MEMORY_DMA, NV_ESC_RM_UNMAP_MEMORY, NV_ESC_RM_UNMAP_MEMORY_DMA,
    NV_ESC_RM_VID_HEAP_CONTROL, NV_ESC_STATUS_CODE, NV_ESC_WAIT_OPEN_COMPLETE, NV_IOCTL_MAGIC,
    NvIoctlAllocOsEvent, NvIoctlCardInfo, NvIoctlFreeOsEvent, NvIoctlNvos02ParametersWithFd,
    NvIoctlNvos33ParametersWithFd, NvIoctlQueryDeviceIntr, NvIoctlRegisterFd, NvIoctlRmApiVersion,
    NvIoctlStatusCode, NvIoctlWaitOpenComplete, Nvos00Parameters, Nvos05Parameters,
    Nvos30Parameters, Nvos32Parameters, Nvos34Parameters, Nvos39Parameters, Nvos41Parameters,
    Nvos46Parameters, Nvos47Parameters, Nvos49Parameters, Nvos54Parameters, Nvos55Parameters,
    Nvos64Parameters,
};

/// The command of the escape `nr` with the parameters `T`.
const fn escape<T>(nr: u32) -> u32 {
    let [nr, 0, 0, 0] = nr.to_le_bytes() else {
        panic!("the number of an escape fits in the number of a command");
    };
    iowr::<T>(NV_IOCTL_MAGIC, nr)
}

/// `NV_ESC_CARD_INFO` with one card.
pub const CARD_INFO: u32 = escape::<NvIoctlCardInfo>(NV_ESC_CARD_INFO);
/// `NV_ESC_CHECK_VERSION_STR`.
pub const CHECK_VERSION_STR: u32 = escape::<NvIoctlRmApiVersion>(NV_ESC_CHECK_VERSION_STR);
/// `NV_ESC_ATTACH_GPUS_TO_FD` with one GPU.
pub const ATTACH_GPUS_TO_FD: u32 = escape::<u32>(NV_ESC_ATTACH_GPUS_TO_FD);
/// `NV_ESC_STATUS_CODE`.
pub const STATUS_CODE: u32 = escape::<NvIoctlStatusCode>(NV_ESC_STATUS_CODE);
/// `NV_ESC_QUERY_DEVICE_INTR`.
pub const QUERY_DEVICE_INTR: u32 = escape::<NvIoctlQueryDeviceIntr>(NV_ESC_QUERY_DEVICE_INTR);
/// `NV_ESC_WAIT_OPEN_COMPLETE`.
pub const WAIT_OPEN_COMPLETE: u32 = escape::<NvIoctlWaitOpenComplete>(NV_ESC_WAIT_OPEN_COMPLETE);
/// `NV_ESC_RM_FREE`.
pub const RM_FREE: u32 = escape::<Nvos00Parameters>(NV_ESC_RM_FREE);
/// `NV_ESC_RM_ALLOC_OBJECT`.
pub const RM_ALLOC_OBJECT: u32 = escape::<Nvos05Parameters>(NV_ESC_RM_ALLOC_OBJECT);
/// `NV_ESC_RM_CONTROL`.
pub const RM_CONTROL: u32 = escape::<Nvos54Parameters>(NV_ESC_RM_CONTROL);
/// `NV_ESC_RM_ALLOC` with the parameters of `NvRmAlloc`, which userspace of this release sends.
pub const RM_ALLOC: u32 = escape::<Nvos64Parameters>(NV_ESC_RM_ALLOC);
/// `NV_ESC_RM_DUP_OBJECT`.
pub const RM_DUP_OBJECT: u32 = escape::<Nvos55Parameters>(NV_ESC_RM_DUP_OBJECT);
/// `NV_ESC_RM_IDLE_CHANNELS`.
pub const RM_IDLE_CHANNELS: u32 = escape::<Nvos30Parameters>(NV_ESC_RM_IDLE_CHANNELS);
/// `NV_ESC_RM_VID_HEAP_CONTROL`.
pub const RM_VID_HEAP_CONTROL: u32 = escape::<Nvos32Parameters>(NV_ESC_RM_VID_HEAP_CONTROL);
/// `NV_ESC_RM_ALLOC_CONTEXT_DMA2`.
pub const RM_ALLOC_CONTEXT_DMA2: u32 = escape::<Nvos39Parameters>(NV_ESC_RM_ALLOC_CONTEXT_DMA2);
/// `NV_ESC_RM_BIND_CONTEXT_DMA`.
pub const RM_BIND_CONTEXT_DMA: u32 = escape::<Nvos49Parameters>(NV_ESC_RM_BIND_CONTEXT_DMA);
/// `NV_ESC_RM_MAP_MEMORY_DMA`.
pub const RM_MAP_MEMORY_DMA: u32 = escape::<Nvos46Parameters>(NV_ESC_RM_MAP_MEMORY_DMA);
/// `NV_ESC_RM_UNMAP_MEMORY_DMA`.
pub const RM_UNMAP_MEMORY_DMA: u32 = escape::<Nvos47Parameters>(NV_ESC_RM_UNMAP_MEMORY_DMA);
/// `NV_ESC_REGISTER_FD`.
pub const REGISTER_FD: u32 = escape::<NvIoctlRegisterFd>(NV_ESC_REGISTER_FD);
/// `NV_ESC_RM_ALLOC_MEMORY`.
pub const RM_ALLOC_MEMORY: u32 = escape::<NvIoctlNvos02ParametersWithFd>(NV_ESC_RM_ALLOC_MEMORY);
/// `NV_ESC_RM_MAP_MEMORY`.
pub const RM_MAP_MEMORY: u32 = escape::<NvIoctlNvos33ParametersWithFd>(NV_ESC_RM_MAP_MEMORY);
/// `NV_ESC_RM_UNMAP_MEMORY`.
pub const RM_UNMAP_MEMORY: u32 = escape::<Nvos34Parameters>(NV_ESC_RM_UNMAP_MEMORY);
/// `NV_ESC_ALLOC_OS_EVENT`.
pub const ALLOC_OS_EVENT: u32 = escape::<NvIoctlAllocOsEvent>(NV_ESC_ALLOC_OS_EVENT);
/// `NV_ESC_FREE_OS_EVENT`.
pub const FREE_OS_EVENT: u32 = escape::<NvIoctlFreeOsEvent>(NV_ESC_FREE_OS_EVENT);
/// `NV_ESC_RM_GET_EVENT_DATA`.
pub const RM_GET_EVENT_DATA: u32 = escape::<Nvos41Parameters>(NV_ESC_RM_GET_EVENT_DATA);
