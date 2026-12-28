// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::ffi::CStr;

use ftlproxy_core::walk::{Dir, Field, NO_FILE, Name, Rule, Visitor, Walk};
use ftlproxy_uapi_nvidia::rm::{
    NV_SEMAPHORE_SURFACE_CTRL_CMD_REGISTER_WAITER, NV_SEMAPHORE_SURFACE_CTRL_CMD_UNREGISTER_WAITER,
    NV_VERSION_STRING, NV0000_CTRL_CMD_OS_UNIX_EXPORT_OBJECT_TO_FD,
    NV0000_CTRL_CMD_SYSTEM_GET_BUILD_VERSION, NV00FD_CTRL_CMD_ATTACH_GPU, NV01_EVENT_OS_EVENT,
    NV01_MEMORY_LOCAL_USER, NV01_MEMORY_SYSTEM, NV01_MEMORY_SYSTEM_DYNAMIC,
    NV01_MEMORY_SYSTEM_OS_DESCRIPTOR, NV01_ROOT_CLIENT, NV0080_CTRL_CMD_GPU_GET_CLASSLIST,
    NV0080_CTRL_CMD_GPU_GET_CLASSLIST_V2, NV83DE_CTRL_CMD_DEBUG_READ_MEMORY,
    NV83DE_CTRL_CMD_READ_SURFACE, NV83DE_CTRL_CMD_WRITE_SURFACE, NV2080_CTRL_CMD_GPU_GET_INFO,
    NVB8B0_VIDEO_DECODER, NVOS30_FLAGS_CHANNEL_LIST, NVOS32_FUNCTION_ALLOC_OS_DESCRIPTOR,
    NVOS32_FUNCTION_ALLOC_SIZE, NVOS32_FUNCTION_HW_ALLOC, NVOS54_FLAGS_FINN_SERIALIZED,
    Nv0005AllocParameters, NvBspAllocationParameters, NvChannelAllocParams,
    NvGrAllocationParameters, NvIoctlAllocOsEvent, NvIoctlFreeOsEvent,
    NvIoctlNvos02ParametersWithFd, NvIoctlNvos33ParametersWithFd, NvIoctlRegisterFd,
    NvSemaphoreSurfaceCtrlRegisterWaiterParams, Nvhandle, Nvos02Parameters, Nvos05Parameters,
    Nvos30Parameters, Nvos32Parameters, Nvos39Parameters, Nvos41Parameters, Nvos46Parameters,
    Nvos49Parameters, Nvos54Parameters, Nvos55Parameters, Nvos64Parameters, RsAccessMask, TURING_A,
    TURING_CHANNEL_GPFIFO_A, TURING_USERMODE_A,
};
use ftlproxy_wire::Errno;

use super::{NAMED, Recorder, Seen, refusal, walked};
use crate::class::{CLASSES, Params, class_params};
use crate::rm::{
    Alloc, AllocContextDma2, AllocMemory, AllocObject, AllocOsEvent, BindContextDma, Control,
    DupObject, FreeOsEvent, GetEventData, IdleChannels, MapMemory, MapMemoryDma,
    NV0000_CTRL_CMD_CLIENT_SUBSCRIBE_TO_IMEX_CHANNEL, OsEventParams, POINTER_CONTROLS, RegisterFd,
    RegisterWaiter, VidHeapControl,
};
use crate::{RELEASE, Refusal};

fn control(cmd: u32, flags: u32) -> Nvos54Parameters {
    sized_control(cmd, flags, 24)
}

fn sized_control(cmd: u32, flags: u32, params_size: u32) -> Nvos54Parameters {
    Nvos54Parameters {
        h_client: 1,
        h_object: 2,
        cmd,
        flags,
        params: 0x1000,
        params_size,
        status: 0,
    }
}

#[test]
fn a_control_whose_parameters_hold_no_pointer_carries_them_both_ways_without_flags() {
    let cmd = NV0080_CTRL_CMD_GPU_GET_CLASSLIST_V2;
    assert!(!POINTER_CONTROLS.contains(&cmd));
    assert_eq!(
        walked::<Control>(control(cmd, 0)),
        [
            Seen::Zero,
            Seen::Scalar,
            Seen::Scalar,
            Seen::Scalar,
            Seen::Blob(0x1000, 24, Dir::InOut),
            Seen::Scalar,
            Seen::Scalar,
        ]
    );
    assert_eq!(Control::selector(&control(cmd, 0)), Some(cmd));
}

#[test]
fn a_control_whose_parameters_hold_a_pointer_is_refused() {
    for cmd in [
        NV0080_CTRL_CMD_GPU_GET_CLASSLIST,
        NV83DE_CTRL_CMD_DEBUG_READ_MEMORY,
        NV83DE_CTRL_CMD_READ_SURFACE,
        NV83DE_CTRL_CMD_WRITE_SURFACE,
    ] {
        for flags in [0, NVOS54_FLAGS_FINN_SERIALIZED] {
            assert_eq!(
                refusal::<Control>(control(cmd, flags)),
                (Refusal::PointerInControl, Errno::EINVAL),
                "{cmd:#x}"
            );
        }
    }
}

#[test]
fn a_control_of_the_old_interface_is_refused() {
    for (cmd, params_size) in [
        (NV0000_CTRL_CMD_SYSTEM_GET_BUILD_VERSION, 24),
        (NV2080_CTRL_CMD_GPU_GET_INFO, 4),
    ] {
        for flags in [0, NVOS54_FLAGS_FINN_SERIALIZED] {
            assert_eq!(
                refusal::<Control>(sized_control(cmd, flags, params_size)),
                (Refusal::PointerInControl, Errno::EINVAL),
                "{cmd:#x}"
            );
        }
    }
}

#[test]
fn a_firmware_control_is_always_refused() {
    let gcx_entry_prerequisite = 0x2080_a7d7;
    for (flags, size) in [(0, 24), (0, 1 << 20), (NVOS54_FLAGS_FINN_SERIALIZED, 24)] {
        assert_eq!(
            refusal::<Control>(sized_control(gcx_entry_prerequisite, flags, size)),
            (Refusal::FirmwareControl, Errno::EINVAL)
        );
    }
}

#[test]
fn a_control_whose_parameters_hold_a_file_descriptor_is_refused() {
    for cmd in [
        NV0000_CTRL_CMD_OS_UNIX_EXPORT_OBJECT_TO_FD,
        NV00FD_CTRL_CMD_ATTACH_GPU,
        NV0000_CTRL_CMD_CLIENT_SUBSCRIBE_TO_IMEX_CHANNEL,
    ] {
        for flags in [0, NVOS54_FLAGS_FINN_SERIALIZED] {
            assert_eq!(
                refusal::<Control>(control(cmd, flags)),
                (Refusal::FileInControl, Errno::EINVAL),
                "{cmd:#x}"
            );
        }
    }
}

#[test]
fn a_control_with_more_parameters_than_the_resource_manager_copies_carries_none() {
    let cmd = NV0080_CTRL_CMD_GPU_GET_CLASSLIST_V2;
    assert_eq!(
        walked::<Control>(sized_control(cmd, 0, 1 << 20))[4],
        Seen::Blob(0x1000, 1 << 20, Dir::InOut)
    );
    assert_eq!(
        walked::<Control>(sized_control(cmd, 0, (1 << 20) + 1))[4],
        Seen::Blob(0x1000, 0, Dir::InOut)
    );
}

fn alloc(class: u32, params: u64, rights: u64) -> Nvos64Parameters {
    Nvos64Parameters {
        h_root: 1,
        h_object_parent: 2,
        h_object_new: 3,
        h_class: class,
        p_alloc_parms: params,
        p_rights_requested: rights,
        params_size: 8,
        ..Nvos64Parameters::default()
    }
}

#[test]
fn an_allocation_carries_as_many_bytes_as_the_class_takes_and_requires_zero_flags() {
    let channel = u32::try_from(size_of::<NvChannelAllocParams>()).unwrap();
    assert_eq!(
        walked::<Alloc>(alloc(TURING_CHANNEL_GPFIFO_A, 0x2000, 0)),
        [
            Seen::Zero,
            Seen::Scalar,
            Seen::Scalar,
            Seen::Scalar,
            Seen::Scalar,
            Seen::Blob(0x2000, channel, Dir::InOut),
            Seen::Blob(0, 0, Dir::In),
            Seen::Scalar,
            Seen::Scalar,
            Seen::Reserved,
        ]
    );
    assert_eq!(
        Alloc::selector(&alloc(TURING_CHANNEL_GPFIFO_A, 0x2000, 0)),
        Some(TURING_CHANNEL_GPFIFO_A)
    );
}

#[test]
fn optional_parameters_cross_only_behind_a_pointer_and_a_class_without_them_takes_none() {
    let gr = u32::try_from(size_of::<NvGrAllocationParameters>()).unwrap();
    assert_eq!(
        walked::<Alloc>(alloc(TURING_A, 0x2000, 0))[5],
        Seen::Blob(0x2000, gr, Dir::InOut)
    );
    assert_eq!(
        walked::<Alloc>(alloc(TURING_A, 0, 0))[5],
        Seen::Blob(0, 0, Dir::InOut)
    );
    assert_eq!(
        walked::<Alloc>(alloc(TURING_USERMODE_A, 0x2000, 0))[5],
        Seen::Blob(0x2000, 0, Dir::InOut)
    );
}

#[test]
fn an_allocation_of_a_class_whose_parameters_the_walks_do_not_know_is_refused() {
    for class in [
        NV01_MEMORY_SYSTEM_OS_DESCRIPTOR,
        0x003f, // NV01_MEMORY_LOCAL_PRIVILEGED
        0x2081, // NV2081_BINAPI
        0x83de, // GT200_DEBUGGER
        0x00e0, // NV_MEMORY_EXPORT
    ] {
        assert_eq!(class_params(class), None, "{class:#x}");
        assert_eq!(
            refusal::<Alloc>(alloc(class, 0x2000, 0)),
            (Refusal::UnknownClass, Errno::EINVAL),
            "{class:#x}"
        );
    }
}

#[test]
fn allowed_classes_report_their_resource_list_parameter_sizes() {
    assert_eq!(
        class_params(NV01_ROOT_CLIENT),
        Some(Params::Bytes(waiter_size::<Nvhandle>()))
    );
    assert_eq!(
        class_params(NVB8B0_VIDEO_DECODER),
        Some(Params::Bytes(waiter_size::<NvBspAllocationParameters>()))
    );
    assert_eq!(CLASSES.len(), 96);
}

#[test]
fn an_allocation_that_asks_for_rights_sends_them() {
    let rights = u32::try_from(size_of::<RsAccessMask>()).unwrap();
    assert_eq!(
        walked::<Alloc>(alloc(TURING_A, 0x2000, 0x3000))[6],
        Seen::Blob(0x3000, rights, Dir::In)
    );
}

#[test]
fn every_class_is_listed_once() {
    let mut classes = CLASSES.map(|(class, _)| class);
    classes.sort_unstable();
    assert!(classes.windows(2).all(|pair| pair[0] != pair[1]));
}

#[test]
fn the_walks_follow_the_release_whose_sources_the_build_reads() {
    let built = CStr::from_bytes_with_nul(NV_VERSION_STRING).unwrap();
    assert_eq!(built.to_str(), Ok(RELEASE));
}

#[test]
fn a_mapping_into_a_gpu_address_space_keeps_its_padding_out() {
    let seen = walked::<MapMemoryDma>(Nvos46Parameters::default());
    let reserved = seen.iter().filter(|seen| **seen == Seen::Reserved).count();
    assert_eq!((seen.len(), reserved), (13, 2));
}

#[test]
fn dup_object_allows_same_client_and_refuses_foreign_client() {
    let same = Nvos55Parameters {
        h_client: 7,
        h_client_src: 7,
        ..Nvos55Parameters::default()
    };
    assert_eq!(walked::<DupObject>(same), [Seen::Scalar; 7]);
    let foreign = Nvos55Parameters {
        h_client: 7,
        h_client_src: 8,
        ..Nvos55Parameters::default()
    };
    assert_eq!(
        refusal::<DupObject>(foreign),
        (Refusal::ForeignClient, Errno::EINVAL)
    );
}

fn named_files(seen: &[Seen]) -> usize {
    let file = Seen::Named(Name::CharacterFile);
    seen.iter().filter(|seen| **seen == file).count()
}

#[test]
fn a_mapping_for_the_cpu_names_the_device_file_that_keeps_it() {
    let seen = walked::<MapMemory>(NvIoctlNvos33ParametersWithFd::default());
    assert_eq!(named_files(&seen), 1);
    assert_eq!(seen[9], Seen::Named(Name::CharacterFile));
}

#[test]
fn a_registration_names_the_control_file_it_links() {
    let registration = NvIoctlRegisterFd { ctl_fd: 3 };
    assert_eq!(
        walked::<RegisterFd>(registration),
        [Seen::Named(Name::CharacterFile)]
    );
}

fn alloc_memory(class: u32) -> NvIoctlNvos02ParametersWithFd {
    NvIoctlNvos02ParametersWithFd {
        params: Nvos02Parameters {
            h_class: class,
            p_memory: 0x4000,
            ..Nvos02Parameters::default()
        },
        fd: 4,
        ..NvIoctlNvos02ParametersWithFd::default()
    }
}

#[test]
fn an_allocation_of_system_memory_names_the_device_file_that_keeps_its_mapping() {
    for class in [NV01_MEMORY_SYSTEM, NV01_MEMORY_SYSTEM_DYNAMIC] {
        let seen = walked::<AllocMemory>(alloc_memory(class));
        assert_eq!(named_files(&seen), 1);
        assert_eq!(AllocMemory::selector(&alloc_memory(class)), Some(class));
    }
}

#[test]
fn an_allocation_of_memory_at_an_address_of_the_caller_or_of_another_class_is_refused() {
    assert_eq!(
        refusal::<AllocMemory>(alloc_memory(NV01_MEMORY_SYSTEM_OS_DESCRIPTOR)),
        (Refusal::CallerMemory, Errno::EINVAL)
    );
    for class in [
        NV01_EVENT_OS_EVENT,
        NV01_MEMORY_LOCAL_USER,
        0x003f, // NV01_MEMORY_LOCAL_PRIVILEGED
        0x0076, // NV01_MEMORY_FRAMEBUFFER_CONSOLE
    ] {
        assert_eq!(
            refusal::<AllocMemory>(alloc_memory(class)),
            (Refusal::UnknownClass, Errno::EINVAL),
            "{class:#x}"
        );
    }
}

#[test]
fn an_allocation_of_an_os_event_walks_its_parameters_both_ways() {
    assert_eq!(class_params(NV01_EVENT_OS_EVENT), Some(Params::OsEvent));
    assert_eq!(
        walked::<Alloc>(alloc(NV01_EVENT_OS_EVENT, 0x2000, 0))[5],
        Seen::Array(0x2000, 1, Dir::InOut)
    );
}

#[test]
fn the_parameters_of_an_os_event_name_the_file_in_the_low_half_of_their_data() {
    let mut params = Nv0005AllocParameters {
        data: 1 << 32 | 4,
        ..Nv0005AllocParameters::default()
    };
    let mut recorder = Recorder::default();
    assert_eq!(OsEventParams::walk(&mut params, &mut recorder), Ok(()));
    assert_eq!(params.data, 1 << 32 | u64::from(NAMED));
    assert_eq!(
        recorder.seen[4..],
        [Seen::Named(Name::CharacterFile), Seen::Zero]
    );
}

struct MissingFile(Option<Refusal>);

impl Visitor for MissingFile {
    type Error = ();

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), ()> {
        Ok(())
    }
    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        Ok(())
    }
    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), ()> {
        Ok(())
    }
    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), ()> {
        Ok(())
    }
    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), ()> {
        Ok(())
    }
    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), ()> {
        unreachable!()
    }
    fn chain<L: ftlproxy_core::walk::Link>(&mut self, _: &mut u64) -> Result<(), ()> {
        unreachable!()
    }
    fn syncs<S: ftlproxy_core::walk::WaitSyncs + ftlproxy_core::walk::SignalSyncs>(
        &mut self,
        _: ftlproxy_core::walk::SyncArray<'_>,
        _: ftlproxy_core::walk::SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!()
    }
    fn split_syncs<W: ftlproxy_core::walk::WaitSyncs, S: ftlproxy_core::walk::SignalSyncs>(
        &mut self,
        _: ftlproxy_core::walk::SyncArray<'_>,
        _: ftlproxy_core::walk::SyncArray<'_>,
        _: ftlproxy_core::walk::SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!()
    }
    fn record_list<R: ftlproxy_core::walk::RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: ftlproxy_core::walk::SubmittedWork,
    ) -> Result<(), ()> {
        unreachable!()
    }
    fn names(&mut self, field: &mut u32, _: Name) -> Result<(), ()> {
        *field = NO_FILE;
        Ok(())
    }
    fn object_fact(
        &mut self,
        _: &mut u64,
        _: ftlproxy_core::walk::FactObject,
        _: ftlproxy_core::walk::ObjectFact,
    ) -> Result<(), ()> {
        unreachable!()
    }
    fn device_fact(&mut self, _: &mut u32, _: ftlproxy_core::walk::DeviceFact) -> Result<(), ()> {
        unreachable!()
    }
    fn binds(
        &mut self,
        _: ftlproxy_core::walk::BoundObject<'_>,
        _: ftlproxy_core::walk::Binding,
    ) -> Result<(), ()> {
        unreachable!()
    }
    fn uses<F: ftlproxy_core::walk::Feature>(&mut self, _: F) -> Result<(), ()> {
        unreachable!()
    }
    fn mutates_session(&mut self) {}
    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), ()> {
        self.0 = rule.downcast::<Refusal>().copied();
        Err(())
    }
    fn payload(&mut self, _: &mut [u8]) -> Result<(), ()> {
        Ok(())
    }
}

#[test]
fn an_os_event_is_added_and_removed_under_a_named_file_and_refuses_no_file() {
    let event = [
        Seen::Scalar,
        Seen::Scalar,
        Seen::Named(Name::CharacterFile),
        Seen::Scalar,
    ];
    assert_eq!(
        walked::<AllocOsEvent>(NvIoctlAllocOsEvent::default()),
        event
    );
    assert_eq!(walked::<FreeOsEvent>(NvIoctlFreeOsEvent::default()), event);

    let mut missing = MissingFile(None);
    let mut alloc = NvIoctlAllocOsEvent::default();
    assert_eq!(AllocOsEvent::walk(&mut alloc, &mut missing), Err(()));
    assert_eq!(missing.0, Some(Refusal::NoEventFile));
}

#[test]
fn the_data_of_an_event_crosses_both_ways_so_that_it_stays_without_an_event() {
    let read = Nvos41Parameters {
        p_event: 0x5000,
        ..Nvos41Parameters::default()
    };
    assert_eq!(
        walked::<GetEventData>(read),
        [
            Seen::Blob(0x5000, 16, Dir::InOut),
            Seen::Scalar,
            Seen::Scalar
        ]
    );
}

fn waiter_size<T>() -> u32 {
    u32::try_from(size_of::<T>()).unwrap()
}

#[test]
fn a_control_of_a_waiter_of_a_semaphore_surface_walks_its_parameters() {
    let register = waiter_size::<NvSemaphoreSurfaceCtrlRegisterWaiterParams>();
    for (cmd, size) in [
        (NV_SEMAPHORE_SURFACE_CTRL_CMD_REGISTER_WAITER, register),
        (
            NV_SEMAPHORE_SURFACE_CTRL_CMD_UNREGISTER_WAITER,
            register - 8,
        ),
    ] {
        assert_eq!(
            walked::<Control>(sized_control(cmd, 0, size))[4],
            Seen::Array(0x1000, 1, Dir::InOut),
            "{cmd:#x}"
        );
        assert_eq!(
            refusal::<Control>(sized_control(cmd, 0, size - 1)),
            (Refusal::FileInControl, Errno::EINVAL),
            "{cmd:#x}"
        );
    }
}

#[test]
fn a_waiter_names_the_file_of_its_event_unless_it_asks_for_none() {
    let mut waiter = NvSemaphoreSurfaceCtrlRegisterWaiterParams {
        notification_handle: 7,
        ..Default::default()
    };
    let mut recorder = Recorder::default();
    assert_eq!(RegisterWaiter::walk(&mut waiter, &mut recorder), Ok(()));
    assert_eq!(waiter.notification_handle, u64::from(NAMED));
    assert_eq!(
        recorder.seen[3..],
        [Seen::Named(Name::CharacterFile), Seen::Zero]
    );

    let mut none = NvSemaphoreSurfaceCtrlRegisterWaiterParams::default();
    let mut recorder = Recorder::default();
    assert_eq!(RegisterWaiter::walk(&mut none, &mut recorder), Ok(()));
    assert_eq!(none.notification_handle, 0);
    assert_eq!(recorder.seen[3..], [Seen::Scalar]);
}

#[test]
fn alloc_object_gates_on_zero_param_known_classes() {
    let ok = Nvos05Parameters {
        h_class: TURING_USERMODE_A,
        ..Nvos05Parameters::default()
    };
    assert_eq!(walked::<AllocObject>(ok), [Seen::Scalar; 5]);
    assert_eq!(AllocObject::selector(&ok), Some(TURING_USERMODE_A));
    for class in [
        TURING_A,
        NV01_EVENT_OS_EVENT,
        NV01_MEMORY_SYSTEM_OS_DESCRIPTOR,
    ] {
        assert_eq!(
            refusal::<AllocObject>(Nvos05Parameters {
                h_class: class,
                ..ok
            }),
            (Refusal::UnknownClass, Errno::EINVAL),
            "{class:#x}"
        );
    }
}

#[test]
fn idle_channels_marshals_handle_lists_and_refuses_oversized_arrays() {
    let list = Nvos30Parameters {
        num_channels: 3,
        ph_clients: 0x1000,
        ph_devices: 0x2000,
        ph_channels: 0x3000,
        flags: NVOS30_FLAGS_CHANNEL_LIST << 4,
        ..Nvos30Parameters::default()
    };
    assert_eq!(
        walked::<IdleChannels>(list)[4..7],
        [
            Seen::Blob(0x1000, 12, Dir::In),
            Seen::Blob(0x2000, 12, Dir::In),
            Seen::Blob(0x3000, 12, Dir::In),
        ]
    );
    let single = Nvos30Parameters {
        flags: 1 << 4,
        ..list
    };
    assert_eq!(
        walked::<IdleChannels>(single)[4..7],
        [
            Seen::Blob(0x1000, 0, Dir::In),
            Seen::Blob(0x2000, 0, Dir::In),
            Seen::Blob(0x3000, 0, Dir::In),
        ]
    );
    assert_eq!(
        refusal::<IdleChannels>(Nvos30Parameters {
            num_channels: (1 << 18) + 1,
            ..list
        }),
        (Refusal::OversizedArray, Errno::EINVAL)
    );
}

#[test]
fn vid_heap_control_forwards_allowed_functions_and_refuses_others() {
    let alloc_size = Nvos32Parameters {
        function: NVOS32_FUNCTION_ALLOC_SIZE,
        ..Nvos32Parameters::default()
    };
    assert_eq!(
        VidHeapControl::selector(&alloc_size),
        Some(NVOS32_FUNCTION_ALLOC_SIZE)
    );
    assert_eq!(walked::<VidHeapControl>(alloc_size).len(), 10);
    assert_eq!(
        refusal::<VidHeapControl>(Nvos32Parameters {
            function: NVOS32_FUNCTION_ALLOC_OS_DESCRIPTOR,
            ..alloc_size
        }),
        (Refusal::CallerMemory, Errno::EINVAL)
    );
    assert_eq!(
        refusal::<VidHeapControl>(Nvos32Parameters {
            function: NVOS32_FUNCTION_HW_ALLOC,
            ..alloc_size
        }),
        (Refusal::PointerInEscape, Errno::EINVAL)
    );
    assert_eq!(
        refusal::<VidHeapControl>(Nvos32Parameters {
            function: 0xffff,
            ..alloc_size
        }),
        (Refusal::UnknownFunction, Errno::EINVAL)
    );
}

#[test]
fn context_dma_walks_inline_fields() {
    let ctx = walked::<AllocContextDma2>(Nvos39Parameters::default());
    assert_eq!(
        ctx.iter().filter(|seen| **seen == Seen::Reserved).count(),
        2
    );
    assert_eq!(
        walked::<BindContextDma>(Nvos49Parameters::default()),
        [Seen::Scalar; 4]
    );
}
