// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The meaning of the uAPI of nvidia-open: the walks of the ioctls of the render node of
//! nvidia-drm, [`Nvidia`], and of the escapes of the resource manager on the device files
//! `nvidiactl` and `nvidiaN`, [`ResourceManager`]. The module [`guest`] implements
//! [`ftlproxy_core::driver::Driver`] for both.
//!
//! The walks follow nvidia-open [`RELEASE`], read 2026-12-18. The userspace of nvidia-open opens
//! the device file of a GPU by the minor that `NV_ESC_CARD_INFO` reports, so the guest presents the
//! device file of its GPU at the minor of its host file. A file descriptor in the parameters of an
//! escape crosses as the session of the device file it names, and as -1 if it names no device file
//! of the vendor, under which `NV_ESC_ALLOC_OS_EVENT` adds no event. The guest forwards no control
//! whose parameters hold a pointer or a file descriptor that the walk does not translate, and none
//! for the firmware of the GPU, whose parameters nvidia-open does not describe. Controls and
//! allocations cross without flags, so their parameters are never serialized.

#![no_std]
#![forbid(unsafe_code)]

/// The release of nvidia-open whose resource manager the walks follow: which controls hold
/// pointers in their parameters and how many bytes of parameters each class takes. A build from
/// the sources of another release fails the test that compares this release with theirs until the
/// walks are checked against that release.
pub const RELEASE: &str = "595.112.07";

use core::ffi::CStr;

use ftlproxy_core::DrmName;
use ftlproxy_core::character::{CharacterDevice, CharacterDevices, CharacterNode, Memory, Minor};
use ftlproxy_core::drm::GemClose;
use ftlproxy_core::walk::{Ioctl, Registry, Rule, Visitor};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi_nvidia::escape::{
    ALLOC_OS_EVENT, ATTACH_GPUS_TO_FD, CARD_INFO, CHECK_VERSION_STR, FREE_OS_EVENT,
    QUERY_DEVICE_INTR, REGISTER_FD, RM_ALLOC, RM_ALLOC_CONTEXT_DMA2, RM_ALLOC_MEMORY,
    RM_ALLOC_OBJECT, RM_BIND_CONTEXT_DMA, RM_CONTROL, RM_DUP_OBJECT, RM_FREE, RM_GET_EVENT_DATA,
    RM_IDLE_CHANNELS, RM_MAP_MEMORY, RM_MAP_MEMORY_DMA, RM_UNMAP_MEMORY, RM_UNMAP_MEMORY_DMA,
    RM_VID_HEAP_CONTROL, STATUS_CODE, WAIT_OPEN_COMPLETE,
};
use ftlproxy_uapi_nvidia::{
    DRM_IOCTL_NVIDIA_DMABUF_SUPPORTED, DRM_IOCTL_NVIDIA_FENCE_SUPPORTED,
    DRM_IOCTL_NVIDIA_GET_DEV_INFO, DRM_IOCTL_NVIDIA_GET_DRM_FILE_UNIQUE_ID,
};
use ftlproxy_wire::Errno;

pub mod class;
pub mod escape;
pub mod guest;
pub mod register;
pub mod render;
pub mod rm;

/// The name of the DRM driver of the host whose uAPI this crate describes, as
/// `DRM_IOCTL_VERSION` reports it (`nv_drm_driver` in `kernel-open/nvidia-drm/nvidia-drm-drv.c`).
pub const DRIVER_NAME: &str = "nvidia-drm";

/// The major number of the device files of the resource manager (`NV_MAJOR_DEVICE_NUMBER` in
/// `kernel-open/common/inc/nv-chardev-numbers.h`).
const MAJOR: u32 = 195;

/// The permission bits that nvidia-open gives its device files unless a module parameter changes
/// them (`NV_REG_DEVICE_FILE_MODE` in `kernel-open/nvidia/nv-reg.h`).
const MODE: u16 = 0o666;

/// The device file of the control of the resource manager (`NV_MINOR_DEVICE_NUMBER_CONTROL_DEVICE`
/// in `kernel-open/common/inc/nv-chardev-numbers.h`), whose mappings map system memory
/// (`nvidia_mmap_helper` in `kernel-open/nvidia/nv-mmap.c`).
pub const CONTROL: CharacterNode = node(c"nvidiactl", Minor::Fixed(255), Memory::System);

/// The device file of the GPU, `/dev/nvidiaN` for its minor `N` (the description of
/// `NVreg_EnableNonblockingOpen` in `kernel-open/nvidia/nv-reg.h`), whose mappings map the BARs of
/// the GPU (`nvidia_mmap_helper`), among them its registers.
pub const GPU: CharacterNode = node(c"nvidia", Minor::OfHostFile, Memory::Device);

const fn node(name: &'static CStr, minor: Minor, maps: Memory) -> CharacterNode {
    CharacterNode {
        name,
        major: MAJOR,
        minor,
        mode: MODE,
        maps,
    }
}

/// Why a walk refuses a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// A control whose parameters hold a pointer, which the resource manager follows in the address
    /// space of the caller.
    PointerInControl,
    /// A control whose parameters hold a file descriptor, which the resource manager looks up in the
    /// table of the caller.
    FileInControl,
    /// A control for the firmware of the GPU, whose parameters nvidia-open does not describe.
    FirmwareControl,
    /// An array escape whose length is not a whole number of elements.
    PartialElement,
    /// An allocation of a class whose parameters the walks do not know.
    UnknownClass,
    /// An allocation of memory of the caller at an address, which the host would read in its own
    /// address space.
    CallerMemory,
    /// A function of the video heap whose parameters hold a pointer.
    PointerInEscape,
    /// A function of the video heap that the walks do not know.
    UnknownFunction,
    /// An array of more bytes than the resource manager copies for the parameters of a control.
    OversizedArray,
    /// A duplication of an object of another client.
    ForeignClient,
    /// An OS event under a file descriptor that names no device file of the vendor.
    NoEventFile,
}

impl Rule for Refusal {
    fn errno(&self) -> Errno {
        Errno::EINVAL
    }
}

/// The registry of the ioctls of the render node of nvidia-drm that cross to the host, and of
/// `DRM_IOCTL_GEM_CLOSE` of the DRM core.
#[derive(Clone, Copy, Debug, Default)]
pub struct Nvidia;

impl DrmName for Nvidia {
    const DRM_NAME: &'static str = DRIVER_NAME;
}

impl CharacterDevices for Nvidia {
    type Registry = ResourceManager;

    const CHARACTER_DEVICES: &'static [CharacterDevice<ResourceManager>] = &[
        CharacterDevice {
            node: CONTROL,
            registry: ResourceManager,
        },
        CharacterDevice {
            node: GPU,
            registry: ResourceManager,
        },
    ];
}

impl Registry for Nvidia {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        [
            Ioctl::new::<render::GetDevInfo, DRM_IOCTL_NVIDIA_GET_DEV_INFO>(),
            Ioctl::new::<render::Supported, DRM_IOCTL_NVIDIA_FENCE_SUPPORTED>(),
            Ioctl::new::<render::Supported, DRM_IOCTL_NVIDIA_DMABUF_SUPPORTED>(),
            Ioctl::new::<render::GetDrmFileUniqueId, DRM_IOCTL_NVIDIA_GET_DRM_FILE_UNIQUE_ID>(),
            Ioctl::new::<GemClose, DRM_IOCTL_GEM_CLOSE>(),
        ]
        .into_iter()
        .find(|ioctl| ioctl.nr() == nr)
    }
}

/// The registry of the escapes of the resource manager that cross to the host, on `nvidiactl` and
/// on the device file `nvidiaN` of the GPU. The resource manager itself refuses an escape on the file
/// that does not take it. The escapes that change a setting of the host for every client, or that
/// report on every client, do not cross.
#[derive(Clone, Copy, Debug, Default)]
pub struct ResourceManager;

impl Registry for ResourceManager {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        [
            Ioctl::caller_sized::<escape::CardInfo, CARD_INFO>(),
            Ioctl::new::<escape::CheckVersion, CHECK_VERSION_STR>(),
            Ioctl::caller_sized::<escape::AttachGpus, ATTACH_GPUS_TO_FD>(),
            Ioctl::new::<escape::StatusCode, STATUS_CODE>(),
            Ioctl::new::<escape::QueryDeviceIntr, QUERY_DEVICE_INTR>(),
            Ioctl::new::<escape::WaitOpenComplete, WAIT_OPEN_COMPLETE>(),
            Ioctl::new::<rm::Free, RM_FREE>(),
            Ioctl::new::<rm::AllocObject, RM_ALLOC_OBJECT>(),
            Ioctl::new::<rm::Control, RM_CONTROL>(),
            Ioctl::new::<rm::Alloc, RM_ALLOC>(),
            Ioctl::new::<rm::DupObject, RM_DUP_OBJECT>(),
            Ioctl::new::<rm::IdleChannels, RM_IDLE_CHANNELS>(),
            Ioctl::new::<rm::VidHeapControl, RM_VID_HEAP_CONTROL>(),
            Ioctl::new::<rm::AllocContextDma2, RM_ALLOC_CONTEXT_DMA2>(),
            Ioctl::new::<rm::BindContextDma, RM_BIND_CONTEXT_DMA>(),
            Ioctl::new::<rm::MapMemoryDma, RM_MAP_MEMORY_DMA>(),
            Ioctl::new::<rm::UnmapMemoryDma, RM_UNMAP_MEMORY_DMA>(),
            Ioctl::new::<rm::RegisterFd, REGISTER_FD>(),
            Ioctl::new::<rm::MapMemory, RM_MAP_MEMORY>(),
            Ioctl::new::<rm::UnmapMemory, RM_UNMAP_MEMORY>(),
            Ioctl::new::<rm::AllocMemory, RM_ALLOC_MEMORY>(),
            Ioctl::new::<rm::AllocOsEvent, ALLOC_OS_EVENT>(),
            Ioctl::new::<rm::FreeOsEvent, FREE_OS_EVENT>(),
            Ioctl::new::<rm::GetEventData, RM_GET_EVENT_DATA>(),
        ]
        .into_iter()
        .find(|ioctl| ioctl.nr() == nr)
    }
}

#[cfg(test)]
mod tests;
