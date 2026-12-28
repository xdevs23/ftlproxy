// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use core::convert::Infallible;
use std::vec;

use ftlproxy_core::character::called_ioctl;
use ftlproxy_core::driver::{Condition, Driver, DriverState, GuestServices};
use ftlproxy_core::rewrite::ClockId;
use ftlproxy_core::walk::{ArgumentSize, Operation, Registry};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::{ioc_nr, ioc_size, iowr};
use ftlproxy_uapi_nvidia::escape::{
    ALLOC_OS_EVENT, ATTACH_GPUS_TO_FD, CARD_INFO, CHECK_VERSION_STR, FREE_OS_EVENT,
    QUERY_DEVICE_INTR, REGISTER_FD, RM_ALLOC, RM_ALLOC_CONTEXT_DMA2, RM_ALLOC_MEMORY,
    RM_ALLOC_OBJECT, RM_BIND_CONTEXT_DMA, RM_CONTROL, RM_DUP_OBJECT, RM_FREE, RM_GET_EVENT_DATA,
    RM_IDLE_CHANNELS, RM_MAP_MEMORY, RM_MAP_MEMORY_DMA, RM_UNMAP_MEMORY, RM_UNMAP_MEMORY_DMA,
    RM_VID_HEAP_CONTROL, STATUS_CODE, WAIT_OPEN_COMPLETE,
};
use ftlproxy_uapi_nvidia::rm::{
    NV_ESC_EXPORT_TO_DMABUF_FD, NV_ESC_IOCTL_XFER_CMD, NV_ESC_NUMA_INFO, NV_ESC_RM_ACCESS_REGISTRY,
    NV_ESC_RM_EXPORT_OBJECT_TO_FD, NV_ESC_RM_IMPORT_OBJECT_FROM_FD, NV_ESC_RM_SHARE,
    NV_ESC_RM_UPDATE_DEVICE_MAPPING_INFO, NV_ESC_SET_NUMA_STATUS, NV_ESC_SYS_PARAMS,
    NV_IOCTL_MAGIC, NV01_MEMORY_SYSTEM, NVOS32_FUNCTION_ALLOC_SIZE, NvIoctlCardInfo,
    NvIoctlNvos02ParametersWithFd, Nvos02Parameters, Nvos05Parameters, Nvos21Parameters,
    Nvos32Parameters, Nvos64Parameters, TURING_A, TURING_USERMODE_A,
};
use ftlproxy_uapi_nvidia::{
    DRM_IOCTL_NVIDIA_DMABUF_SUPPORTED, DRM_IOCTL_NVIDIA_FENCE_SUPPORTED,
    DRM_IOCTL_NVIDIA_GEM_ALLOC_NVKMS_MEMORY, DRM_IOCTL_NVIDIA_GEM_EXPORT_DMABUF_MEMORY,
    DRM_IOCTL_NVIDIA_GEM_EXPORT_NVKMS_MEMORY, DRM_IOCTL_NVIDIA_GEM_IDENTIFY_OBJECT,
    DRM_IOCTL_NVIDIA_GEM_IMPORT_NVKMS_MEMORY, DRM_IOCTL_NVIDIA_GEM_IMPORT_USERSPACE_MEMORY,
    DRM_IOCTL_NVIDIA_GEM_MAP_OFFSET, DRM_IOCTL_NVIDIA_GEM_PRIME_FENCE_ATTACH,
    DRM_IOCTL_NVIDIA_GET_CLIENT_CAPABILITY, DRM_IOCTL_NVIDIA_GET_CONNECTOR_ID_FOR_DPY_ID,
    DRM_IOCTL_NVIDIA_GET_CRTC_CRC32, DRM_IOCTL_NVIDIA_GET_CRTC_CRC32_V2,
    DRM_IOCTL_NVIDIA_GET_DEV_INFO, DRM_IOCTL_NVIDIA_GET_DPY_ID_FOR_CONNECTOR_ID,
    DRM_IOCTL_NVIDIA_GET_DRM_FILE_UNIQUE_ID, DRM_IOCTL_NVIDIA_GRANT_PERMISSIONS,
    DRM_IOCTL_NVIDIA_PRIME_FENCE_CONTEXT_CREATE, DRM_IOCTL_NVIDIA_REVOKE_PERMISSIONS,
    DRM_IOCTL_NVIDIA_SEMSURF_FENCE_ATTACH, DRM_IOCTL_NVIDIA_SEMSURF_FENCE_CREATE,
    DRM_IOCTL_NVIDIA_SEMSURF_FENCE_CTX_CREATE, DRM_IOCTL_NVIDIA_SEMSURF_FENCE_WAIT,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::QueueId;
use zerocopy::IntoBytes;

use super::Recorder;
use crate::{Nvidia, ResourceManager};

struct NoServices;

impl GuestServices for NoServices {
    fn mmap_offset(&mut self, _: u32) -> Result<u64, Errno> {
        unreachable!("nvidia answers no call with an mmap offset")
    }
    fn check_queue(&mut self, _: QueueId) -> Result<(), Errno> {
        unreachable!("nvidia answers no call on a queue")
    }
    fn queue_banned(&mut self, _: QueueId) -> Result<bool, Errno> {
        unreachable!("nvidia answers no call on a queue")
    }
    fn clock(&mut self, _: ClockId) -> Result<u64, Errno> {
        unreachable!("nvidia answers no call with a clock")
    }
    fn ticks(&mut self, _: i64, _: bool) -> u64 {
        unreachable!("nvidia answers no call with a wait")
    }
    fn wait(&mut self, _: u64, _: Condition, _: Option<QueueId>, _: u64) -> Result<(), Errno> {
        unreachable!("nvidia answers no call with a wait")
    }
}

const RENDER: [u32; 4] = [
    DRM_IOCTL_NVIDIA_GET_DEV_INFO,
    DRM_IOCTL_NVIDIA_FENCE_SUPPORTED,
    DRM_IOCTL_NVIDIA_DMABUF_SUPPORTED,
    DRM_IOCTL_NVIDIA_GET_DRM_FILE_UNIQUE_ID,
];

const ESCAPES: [u32; 24] = [
    CARD_INFO,
    CHECK_VERSION_STR,
    ATTACH_GPUS_TO_FD,
    STATUS_CODE,
    QUERY_DEVICE_INTR,
    WAIT_OPEN_COMPLETE,
    RM_FREE,
    RM_ALLOC_OBJECT,
    RM_CONTROL,
    RM_ALLOC,
    RM_DUP_OBJECT,
    RM_IDLE_CHANNELS,
    RM_VID_HEAP_CONTROL,
    RM_ALLOC_CONTEXT_DMA2,
    RM_BIND_CONTEXT_DMA,
    RM_MAP_MEMORY_DMA,
    RM_UNMAP_MEMORY_DMA,
    REGISTER_FD,
    RM_MAP_MEMORY,
    RM_UNMAP_MEMORY,
    RM_ALLOC_MEMORY,
    ALLOC_OS_EVENT,
    FREE_OS_EVENT,
    RM_GET_EVENT_DATA,
];

#[test]
fn the_files_of_nvidia_have_no_vm() {
    assert_eq!(Nvidia.file_vm(), None);
    assert_eq!(ResourceManager.file_vm(), None);
    ftlproxy_uapi::assert_indexed_table(Nvidia.commands());
}

#[test]
fn the_guest_forwards_safe_render_ioctls_and_leaves_unbridged_ones_unregistered() {
    for forwarded in RENDER.map(ioc_nr) {
        assert!(Nvidia.forwards(forwarded), "{forwarded:#x}");
        assert_eq!(Nvidia.argument_size(forwarded), Some(ArgumentSize::Struct));
    }
    for unforwarded in [
        DRM_IOCTL_NVIDIA_GEM_ALLOC_NVKMS_MEMORY,
        DRM_IOCTL_NVIDIA_GEM_IDENTIFY_OBJECT,
        DRM_IOCTL_NVIDIA_GEM_PRIME_FENCE_ATTACH,
        DRM_IOCTL_NVIDIA_SEMSURF_FENCE_CTX_CREATE,
        DRM_IOCTL_NVIDIA_SEMSURF_FENCE_ATTACH,
        DRM_IOCTL_NVIDIA_GEM_IMPORT_NVKMS_MEMORY,
        DRM_IOCTL_NVIDIA_GEM_EXPORT_NVKMS_MEMORY,
        DRM_IOCTL_NVIDIA_GEM_EXPORT_DMABUF_MEMORY,
        DRM_IOCTL_NVIDIA_PRIME_FENCE_CONTEXT_CREATE,
        DRM_IOCTL_NVIDIA_SEMSURF_FENCE_CREATE,
        DRM_IOCTL_NVIDIA_SEMSURF_FENCE_WAIT,
        DRM_IOCTL_NVIDIA_GEM_IMPORT_USERSPACE_MEMORY,
        DRM_IOCTL_NVIDIA_GEM_MAP_OFFSET,
        DRM_IOCTL_NVIDIA_GET_CLIENT_CAPABILITY,
        DRM_IOCTL_NVIDIA_GET_CRTC_CRC32,
        DRM_IOCTL_NVIDIA_GET_CRTC_CRC32_V2,
        DRM_IOCTL_NVIDIA_GET_DPY_ID_FOR_CONNECTOR_ID,
        DRM_IOCTL_NVIDIA_GET_CONNECTOR_ID_FOR_DPY_ID,
        DRM_IOCTL_NVIDIA_GRANT_PERMISSIONS,
        DRM_IOCTL_NVIDIA_REVOKE_PERMISSIONS,
    ]
    .map(ioc_nr)
    {
        assert!(!Nvidia.forwards(unforwarded), "{unforwarded:#x}");
        assert!(
            Nvidia.ioctl::<Infallible>(unforwarded).is_none(),
            "{unforwarded:#x}"
        );
    }
    let gem_close = ioc_nr(DRM_IOCTL_GEM_CLOSE);
    assert!(!Nvidia.forwards(gem_close));
    assert!(Nvidia.ioctl::<Infallible>(gem_close).is_some());
}

#[test]
fn the_guest_forwards_the_walked_escapes_and_refuses_those_of_untranslated_pointers_or_files() {
    for escape in ESCAPES {
        let nr = ioc_nr(escape);
        assert!(ResourceManager.forwards(nr), "{nr}");
        assert_eq!(called_ioctl(&ResourceManager, escape), Some(nr), "{nr}");
    }
    for refused in [
        NV_ESC_IOCTL_XFER_CMD,
        NV_ESC_EXPORT_TO_DMABUF_FD,
        NV_ESC_RM_EXPORT_OBJECT_TO_FD,
        NV_ESC_RM_IMPORT_OBJECT_FROM_FD,
        NV_ESC_NUMA_INFO,
        NV_ESC_SYS_PARAMS,
        NV_ESC_SET_NUMA_STATUS,
        NV_ESC_RM_ACCESS_REGISTRY,
        NV_ESC_RM_SHARE,
        NV_ESC_RM_UPDATE_DEVICE_MAPPING_INFO,
    ] {
        assert!(!ResourceManager.forwards(refused), "{refused}");
    }
    assert_eq!(ResourceManager.commands(), []);
}

#[test]
fn an_array_escape_takes_a_command_per_length_and_a_fixed_escape_one_command() {
    for array in [CARD_INFO, ATTACH_GPUS_TO_FD] {
        assert_eq!(
            ResourceManager.argument_size(ioc_nr(array)),
            Some(ArgumentSize::CallerSized)
        );
    }
    let two_cards = iowr::<[NvIoctlCardInfo; 2]>(NV_IOCTL_MAGIC, nr_of(CARD_INFO));
    assert_eq!(
        called_ioctl(&ResourceManager, two_cards),
        Some(ioc_nr(CARD_INFO))
    );
    let fixed = ESCAPES
        .into_iter()
        .filter(|escape| ![CARD_INFO, ATTACH_GPUS_TO_FD].contains(escape));
    for escape in fixed {
        assert_eq!(
            ResourceManager.argument_size(ioc_nr(escape)),
            Some(ArgumentSize::Struct)
        );
    }
    let legacy_alloc = iowr::<Nvos21Parameters>(NV_IOCTL_MAGIC, nr_of(RM_ALLOC));
    assert_ne!(ioc_size(legacy_alloc), ioc_size(RM_ALLOC));
    assert_eq!(called_ioctl(&ResourceManager, legacy_alloc), None);
}

fn nr_of(cmd: u32) -> u8 {
    u8::try_from(ioc_nr(cmd)).expect("the number of an escape fits in a byte")
}

#[test]
fn state_mutating_escapes_mark_the_session_as_mutated_and_queries_do_not() {
    let alloc = Nvos64Parameters {
        h_class: TURING_A,
        ..Nvos64Parameters::default()
    };
    let alloc_object = Nvos05Parameters {
        h_class: TURING_USERMODE_A,
        ..Nvos05Parameters::default()
    };
    let alloc_memory = NvIoctlNvos02ParametersWithFd {
        params: Nvos02Parameters {
            h_class: NV01_MEMORY_SYSTEM,
            ..Nvos02Parameters::default()
        },
        ..NvIoctlNvos02ParametersWithFd::default()
    };
    let vid_heap = Nvos32Parameters {
        function: NVOS32_FUNCTION_ALLOC_SIZE,
        ..Nvos32Parameters::default()
    };
    let mutating = [
        (ATTACH_GPUS_TO_FD, vec![0; 4]),
        (RM_FREE, vec![0; ioc_size(RM_FREE)]),
        (RM_ALLOC_OBJECT, alloc_object.as_bytes().to_vec()),
        (RM_CONTROL, vec![0; ioc_size(RM_CONTROL)]),
        (RM_ALLOC, alloc.as_bytes().to_vec()),
        (RM_DUP_OBJECT, vec![0; ioc_size(RM_DUP_OBJECT)]),
        (RM_IDLE_CHANNELS, vec![0; ioc_size(RM_IDLE_CHANNELS)]),
        (RM_VID_HEAP_CONTROL, vid_heap.as_bytes().to_vec()),
        (
            RM_ALLOC_CONTEXT_DMA2,
            vec![0; ioc_size(RM_ALLOC_CONTEXT_DMA2)],
        ),
        (RM_BIND_CONTEXT_DMA, vec![0; ioc_size(RM_BIND_CONTEXT_DMA)]),
        (RM_MAP_MEMORY_DMA, vec![0; ioc_size(RM_MAP_MEMORY_DMA)]),
        (RM_UNMAP_MEMORY_DMA, vec![0; ioc_size(RM_UNMAP_MEMORY_DMA)]),
        (REGISTER_FD, vec![0; ioc_size(REGISTER_FD)]),
        (RM_MAP_MEMORY, vec![0; ioc_size(RM_MAP_MEMORY)]),
        (RM_UNMAP_MEMORY, vec![0; ioc_size(RM_UNMAP_MEMORY)]),
        (RM_ALLOC_MEMORY, alloc_memory.as_bytes().to_vec()),
        (ALLOC_OS_EVENT, vec![0; ioc_size(ALLOC_OS_EVENT)]),
        (FREE_OS_EVENT, vec![0; ioc_size(FREE_OS_EVENT)]),
        (RM_GET_EVENT_DATA, vec![0; ioc_size(RM_GET_EVENT_DATA)]),
    ];
    for (escape, mut args) in mutating {
        let mut recorder = Recorder::default();
        let ioctl = ResourceManager
            .ioctl::<Recorder>(ioc_nr(escape))
            .expect("a registered escape");
        let walked = ioctl.walk(&mut args, &mut recorder);
        assert_eq!(walked, Ok(()), "{escape:#x}");
        assert!(recorder.mutates, "{escape:#x}");
    }
    let queries = [
        (CARD_INFO, vec![0; size_of::<NvIoctlCardInfo>()]),
        (CHECK_VERSION_STR, vec![0; ioc_size(CHECK_VERSION_STR)]),
        (STATUS_CODE, vec![0; ioc_size(STATUS_CODE)]),
        (QUERY_DEVICE_INTR, vec![0; ioc_size(QUERY_DEVICE_INTR)]),
        (WAIT_OPEN_COMPLETE, vec![0; ioc_size(WAIT_OPEN_COMPLETE)]),
    ];
    for (escape, mut args) in queries {
        let mut recorder = Recorder::default();
        let ioctl = ResourceManager
            .ioctl::<Recorder>(ioc_nr(escape))
            .expect("a registered escape");
        let walked = ioctl.walk(&mut args, &mut recorder);
        assert_eq!(walked, Ok(()), "{escape:#x}");
        assert!(!recorder.mutates, "{escape:#x}");
    }
}

#[test]
fn the_guest_runs_no_other_nvidia_ioctl_itself_and_rewrites_no_reply() {
    let mut guest = NoServices;
    let operations = RENDER.into_iter().chain(ESCAPES).map(|cmd| Operation {
        nr: ioc_nr(cmd),
        selector: None,
    });
    for operation in operations {
        let mut args = [0; 8];
        assert!(Nvidia.local(operation.nr, &mut args, &mut guest).is_none());
        assert!(
            ResourceManager
                .local(operation.nr, &mut args, &mut guest)
                .is_none()
        );
        assert!(Nvidia.rewrite(operation).is_none());
        assert!(ResourceManager.rewrite(operation).is_none());
    }
    let mut create = |_: u32, _: &mut [u8]| -> Result<(), Errno> {
        unreachable!("nvidia creates no object for memory of the caller")
    };
    let mut state = DriverState::default();
    assert_eq!(
        Nvidia.create_memory_object(4096, &mut state, &mut create),
        Err(Errno::EOPNOTSUPP)
    );
    assert_eq!(
        ResourceManager.create_memory_object(4096, &mut state, &mut create),
        Err(Errno::EOPNOTSUPP)
    );
}
