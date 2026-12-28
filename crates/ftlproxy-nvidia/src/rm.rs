// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The escapes of the resource manager, after `RmIoctl` in
//! `src/nvidia/arch/nvalloc/unix/src/escape.c`. Every handle is one that the resource manager gave
//! the client of the call, and the resource manager checks it, so the walks carry handles as they
//! are. A file descriptor in the parameters names an open device file of the resource manager,
//! which crosses as the session of that file.

use core::ffi::c_int;

use ftlproxy_core::walk::{Dir, NO_FILE, Name, Visitor, Walk};
use ftlproxy_uapi::narrow_u32;
use ftlproxy_uapi_nvidia::rm::{
    NV_SEMAPHORE_SURFACE_CTRL_CMD_REGISTER_WAITER, NV_SEMAPHORE_SURFACE_CTRL_CMD_UNREGISTER_WAITER,
    NV0000_CTRL_CMD_NVD_GET_DUMP, NV0000_CTRL_CMD_OS_UNIX_CREATE_EXPORT_OBJECT_FD,
    NV0000_CTRL_CMD_OS_UNIX_EXPORT_OBJECT_TO_FD, NV0000_CTRL_CMD_OS_UNIX_EXPORT_OBJECTS_TO_FD,
    NV0000_CTRL_CMD_OS_UNIX_GET_EXPORT_OBJECT_INFO, NV0000_CTRL_CMD_OS_UNIX_IMPORT_OBJECT_FROM_FD,
    NV0000_CTRL_CMD_OS_UNIX_IMPORT_OBJECTS_FROM_FD, NV0000_CTRL_CMD_SYSTEM_EXECUTE_ACPI_METHOD,
    NV0000_CTRL_CMD_SYSTEM_GET_BUILD_VERSION, NV0000_CTRL_CMD_SYSTEM_GET_P2P_CAPS,
    NV00E0_CTRL_CMD_EXPORT_MEM, NV00FD_CTRL_CMD_ATTACH_GPU, NV01_MEMORY_SYSTEM,
    NV01_MEMORY_SYSTEM_DYNAMIC, NV01_MEMORY_SYSTEM_OS_DESCRIPTOR, NV0041_CTRL_CMD_GET_SURFACE_INFO,
    NV0073_CTRL_CMD_DP_SET_MSA_PROPERTIES, NV0073_CTRL_CMD_SYSTEM_EXECUTE_ACPI_METHOD,
    NV0080_CTRL_CMD_BSP_GET_CAPS, NV0080_CTRL_CMD_DMA_UPDATE_PDE_2, NV0080_CTRL_CMD_FB_GET_CAPS,
    NV0080_CTRL_CMD_FIFO_GET_CAPS, NV0080_CTRL_CMD_FIFO_GET_CHANNELLIST,
    NV0080_CTRL_CMD_GPU_GET_CLASSLIST, NV0080_CTRL_CMD_GR_GET_CAPS, NV0080_CTRL_CMD_GR_GET_INFO,
    NV0080_CTRL_CMD_HOST_GET_CAPS, NV0080_CTRL_CMD_MSENC_GET_CAPS,
    NV83DE_CTRL_CMD_DEBUG_READ_BATCH_MEMORY, NV83DE_CTRL_CMD_DEBUG_READ_MEMORY,
    NV83DE_CTRL_CMD_DEBUG_WRITE_BATCH_MEMORY, NV83DE_CTRL_CMD_DEBUG_WRITE_MEMORY,
    NV83DE_CTRL_CMD_READ_SURFACE, NV83DE_CTRL_CMD_WRITE_SURFACE, NV402C_CTRL_CMD_I2C_INDEXED,
    NV402C_CTRL_CMD_I2C_TRANSACTION, NV2080_CTRL_CMD_BIOS_GET_INFO, NV2080_CTRL_CMD_BIOS_GET_NBSI,
    NV2080_CTRL_CMD_BIOS_GET_NBSI_OBJ, NV2080_CTRL_CMD_BUS_GET_INFO, NV2080_CTRL_CMD_CE_GET_CAPS,
    NV2080_CTRL_CMD_FB_GET_AMAP_CONF, NV2080_CTRL_CMD_FB_GET_CLIENT_ALLOCATION_INFO,
    NV2080_CTRL_CMD_FB_GET_INFO, NV2080_CTRL_CMD_GPU_EXEC_REG_OPS,
    NV2080_CTRL_CMD_GPU_GET_ENGINE_CLASSLIST, NV2080_CTRL_CMD_GPU_GET_ENGINES,
    NV2080_CTRL_CMD_GPU_GET_INFO, NV2080_CTRL_CMD_GPU_RPC_GSP_TEST, NV2080_CTRL_CMD_GR_GET_INFO,
    NV2080_CTRL_CMD_I2C_ACCESS, NV2080_CTRL_CMD_NVD_GET_DUMP, NV2080_CTRL_CMD_RC_READ_VIRTUAL_MEM,
    NV2080_CTRL_GPU_GET_NVENC_SW_SESSION_INFO, NVA0BC_CTRL_CMD_NVENC_SW_SESSION_UPDATE_INFO,
    NVA083_CTRL_CMD_VIRTUAL_DISPLAY_GET_DEFAULT_EDID, NVB06F_CTRL_CMD_GET_ENGINE_CTX_DATA,
    NVB06F_CTRL_CMD_MIGRATE_ENGINE_CTX_DATA, NVOS30_FLAGS_CHANNEL_LIST,
    NVOS32_FUNCTION_ALLOC_OS_DESCRIPTOR, NVOS32_FUNCTION_ALLOC_SIZE,
    NVOS32_FUNCTION_ALLOC_SIZE_RANGE, NVOS32_FUNCTION_ALLOC_TILED_PITCH_HEIGHT,
    NVOS32_FUNCTION_FREE, NVOS32_FUNCTION_GET_MEM_ALIGNMENT, NVOS32_FUNCTION_HW_ALLOC,
    NVOS32_FUNCTION_HW_FREE, NVOS32_FUNCTION_INFO, NVOS32_FUNCTION_REACQUIRE_COMPR,
    NVOS32_FUNCTION_RELEASE_COMPR, Nv0005AllocParameters, NvIoctlAllocOsEvent, NvIoctlFreeOsEvent,
    NvIoctlNvos02ParametersWithFd, NvIoctlNvos33ParametersWithFd, NvIoctlRegisterFd,
    NvSemaphoreSurfaceCtrlRegisterWaiterParams, NvSemaphoreSurfaceCtrlUnregisterWaiterParams,
    Nvhandle, Nvos00Parameters, Nvos05Parameters, Nvos30Parameters, Nvos32Parameters,
    Nvos34Parameters, Nvos39Parameters, Nvos41Parameters, Nvos46Parameters, Nvos47Parameters,
    Nvos49Parameters, Nvos54Parameters, Nvos55Parameters, Nvos64Parameters, Nvunixevent,
    RsAccessMask,
};

use crate::Refusal;
use crate::class::{Params, class_params};

/// The controls whose parameters hold a pointer that `embeddedParamCopyIn` in
/// `src/nvidia/src/kernel/rmapi/embedded_param_copy.c` follows in the address space of the caller,
/// and `NV2080_CTRL_CMD_FB_GET_CLIENT_ALLOCATION_INFO`, whose handler follows its pointers itself
/// (`subdeviceCtrlCmdFbGetClientAllocationInfo_IMPL` in
/// `src/nvidia/src/kernel/gpu/mem_mgr/mem_mgr_ctrl.c`). The case `NV0000_CTRL_CMD_OS_GET_CAPS` of
/// `embeddedParamCopyIn` names a control that no header defines.
pub const POINTER_CONTROLS: [u32; 38] = [
    NV0000_CTRL_CMD_NVD_GET_DUMP,
    NV0000_CTRL_CMD_SYSTEM_GET_P2P_CAPS,
    NV0000_CTRL_CMD_SYSTEM_EXECUTE_ACPI_METHOD,
    NV0041_CTRL_CMD_GET_SURFACE_INFO,
    NV0073_CTRL_CMD_SYSTEM_EXECUTE_ACPI_METHOD,
    NV0080_CTRL_CMD_DMA_UPDATE_PDE_2,
    NV0080_CTRL_CMD_FB_GET_CAPS,
    NV0080_CTRL_CMD_FIFO_GET_CAPS,
    NV0080_CTRL_CMD_FIFO_GET_CHANNELLIST,
    NV0080_CTRL_CMD_GPU_GET_CLASSLIST,
    NV0080_CTRL_CMD_GR_GET_CAPS,
    NV0080_CTRL_CMD_GR_GET_INFO,
    NV0080_CTRL_CMD_HOST_GET_CAPS,
    NV2080_CTRL_CMD_BIOS_GET_INFO,
    NV2080_CTRL_CMD_BIOS_GET_NBSI,
    NV2080_CTRL_CMD_BIOS_GET_NBSI_OBJ,
    NV2080_CTRL_CMD_CE_GET_CAPS,
    NV2080_CTRL_CMD_FB_GET_AMAP_CONF,
    NV2080_CTRL_CMD_FB_GET_CLIENT_ALLOCATION_INFO,
    NV2080_CTRL_CMD_GR_GET_INFO,
    NV2080_CTRL_CMD_GPU_EXEC_REG_OPS,
    NV2080_CTRL_CMD_GPU_GET_ENGINES,
    NV2080_CTRL_CMD_GPU_GET_ENGINE_CLASSLIST,
    NV2080_CTRL_GPU_GET_NVENC_SW_SESSION_INFO,
    NV2080_CTRL_CMD_GPU_RPC_GSP_TEST,
    NV2080_CTRL_CMD_I2C_ACCESS,
    NV2080_CTRL_CMD_NVD_GET_DUMP,
    NV2080_CTRL_CMD_RC_READ_VIRTUAL_MEM,
    NV402C_CTRL_CMD_I2C_INDEXED,
    NV402C_CTRL_CMD_I2C_TRANSACTION,
    NV83DE_CTRL_CMD_DEBUG_READ_MEMORY,
    NV83DE_CTRL_CMD_DEBUG_WRITE_MEMORY,
    NV83DE_CTRL_CMD_DEBUG_READ_BATCH_MEMORY,
    NV83DE_CTRL_CMD_DEBUG_WRITE_BATCH_MEMORY,
    NVA083_CTRL_CMD_VIRTUAL_DISPLAY_GET_DEFAULT_EDID,
    NVA0BC_CTRL_CMD_NVENC_SW_SESSION_UPDATE_INFO,
    NVB06F_CTRL_CMD_GET_ENGINE_CTX_DATA,
    NVB06F_CTRL_CMD_MIGRATE_ENGINE_CTX_DATA,
];

/// The controls that the resource manager serves with the handlers of an old interface when they
/// come without flags, which copy as many bytes of parameters as the old struct has, whatever
/// `params_size` says, and follow the pointers in them in the address space of the caller:
/// `rmDeprecatedControlTable` in `src/nvidia/interface/deprecated/rmapi_deprecated_control.c`.
pub const OLD_STYLE_CONTROLS: [u32; 8] = [
    NV0000_CTRL_CMD_SYSTEM_GET_BUILD_VERSION,
    NV2080_CTRL_CMD_BIOS_GET_INFO,
    NV2080_CTRL_CMD_BUS_GET_INFO,
    NV0080_CTRL_CMD_BSP_GET_CAPS,
    NV2080_CTRL_CMD_GPU_GET_INFO,
    NV0073_CTRL_CMD_DP_SET_MSA_PROPERTIES,
    NV0080_CTRL_CMD_MSENC_GET_CAPS,
    NV2080_CTRL_CMD_FB_GET_INFO,
];

/// The bit of the controls that the resource manager passes to the firmware of the GPU, whose
/// parameters nvidia-open does not describe: `RM_GSS_LEGACY_MASK` in
/// `src/nvidia/interface/deprecated/rmapi_deprecated.h`, whose header the generated bindings cannot
/// include beside the others (read 2026-12-18).
pub const FIRMWARE_CONTROL_BIT: u32 = 0x8000;

/// `NV0000_CTRL_CMD_CLIENT_SUBSCRIBE_TO_IMEX_CHANNEL` in
/// `src/common/sdk/nvidia/inc/ctrl/ctrl0000/ctrl0000client.h`, whose header the generated bindings
/// cannot include beside the others (read 2026-12-18).
pub(crate) const NV0000_CTRL_CMD_CLIENT_SUBSCRIBE_TO_IMEX_CHANNEL: u32 = 0xd08;

/// The controls whose parameters hold a file descriptor that the resource manager looks up in the
/// table of the caller, or that it opens there: the callers of `nv_get_file_private` in
/// `src/nvidia/arch/nvalloc/unix/src/os.c`, the cases of `RmGetDeviceFd` in
/// `src/nvidia/arch/nvalloc/unix/src/escape.c` and the caller of `osImexChannelGet` in
/// `src/nvidia/src/kernel/rmapi/client_resource.c`.
pub const FILE_CONTROLS: [u32; 9] = [
    NV0000_CTRL_CMD_CLIENT_SUBSCRIBE_TO_IMEX_CHANNEL,
    NV0000_CTRL_CMD_OS_UNIX_EXPORT_OBJECT_TO_FD,
    NV0000_CTRL_CMD_OS_UNIX_IMPORT_OBJECT_FROM_FD,
    NV0000_CTRL_CMD_OS_UNIX_GET_EXPORT_OBJECT_INFO,
    NV0000_CTRL_CMD_OS_UNIX_CREATE_EXPORT_OBJECT_FD,
    NV0000_CTRL_CMD_OS_UNIX_EXPORT_OBJECTS_TO_FD,
    NV0000_CTRL_CMD_OS_UNIX_IMPORT_OBJECTS_FROM_FD,
    NV00E0_CTRL_CMD_EXPORT_MEM,
    NV00FD_CTRL_CMD_ATTACH_GPU,
];

/// The most bytes of parameters that the resource manager copies for a control
/// (`RMAPI_PARAM_COPY_MAX_PARAMS_SIZE` in `src/nvidia/inc/kernel/rmapi/param_copy.h`). It fails a
/// control with more in its status (`rmapiParamsAcquire` in
/// `src/nvidia/src/kernel/rmapi/param_copy.c`), so the walk carries no parameters when
/// `params_size` exceeds this limit.
const MAX_CONTROL_PARAMS: u32 = 1 << 20;

/// The `NVOS30_FLAGS_CHANNEL` bitfield (`7:4`) in `src/common/sdk/nvidia/inc/nvos.h`.
const NVOS30_FLAGS_CHANNEL_SHIFT: u32 = 4;
const NVOS30_FLAGS_CHANNEL_MASK: u32 = 0xf;

/// `NV_ESC_RM_FREE`.
pub(crate) struct Free;

impl Walk for Free {
    type Struct = Nvos00Parameters;

    fn walk<V: Visitor>(s: &mut Nvos00Parameters, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.scalar(&mut s.h_root)?;
        v.scalar(&mut s.h_object_parent)?;
        v.scalar(&mut s.h_object_old)?;
        v.scalar(&mut s.status)
    }
}

/// `NV_ESC_RM_ALLOC_OBJECT`, the legacy zero-parameter allocation entry point
/// (`RmDeprecatedAllocObject` in `src/nvidia/interface/deprecated/rmapi_deprecated_misc.c`), gated
/// on [`class_params`] listing the class as one without parameters.
pub(crate) struct AllocObject;

impl Walk for AllocObject {
    type Struct = Nvos05Parameters;

    fn walk<V: Visitor>(s: &mut Nvos05Parameters, v: &mut V) -> Result<(), V::Error> {
        if !matches!(class_params(s.h_class), Some(Params::Bytes(0))) {
            return v.deny(&Refusal::UnknownClass);
        }
        v.mutates_session();
        v.scalar(&mut s.h_root)?;
        v.scalar(&mut s.h_object_parent)?;
        v.scalar(&mut s.h_object_new)?;
        v.scalar(&mut s.h_class)?;
        v.scalar(&mut s.status)
    }

    fn selector(s: &Nvos05Parameters) -> Option<u32> {
        Some(s.h_class)
    }
}

/// `NV_ESC_RM_CONTROL`, whose parameters of `params_size` bytes the resource manager reads and
/// writes, up to [`MAX_CONTROL_PARAMS`]. A control crosses without flags, among which are those that
/// serialize its parameters or bypass the locks of the resource manager.
pub(crate) struct Control;

impl Walk for Control {
    type Struct = Nvos54Parameters;

    fn walk<V: Visitor>(s: &mut Nvos54Parameters, v: &mut V) -> Result<(), V::Error> {
        if s.cmd & FIRMWARE_CONTROL_BIT != 0 {
            return v.deny(&Refusal::FirmwareControl);
        }
        // `_nv8deCtrlCmdReadWriteSurface` in
        // `src/nvidia/src/kernel/gpu/gr/kernel_sm_debugger_session_ctrl.c` copies to and from
        // `opsBuffer[i].pCpuVA` itself.
        if matches!(
            s.cmd,
            NV83DE_CTRL_CMD_READ_SURFACE | NV83DE_CTRL_CMD_WRITE_SURFACE
        ) {
            return v.deny(&Refusal::PointerInControl);
        }
        if POINTER_CONTROLS.contains(&s.cmd) || OLD_STYLE_CONTROLS.contains(&s.cmd) {
            return v.deny(&Refusal::PointerInControl);
        }
        if FILE_CONTROLS.contains(&s.cmd) {
            return v.deny(&Refusal::FileInControl);
        }
        v.must_be_zero(&s.flags)?;
        v.mutates_session();
        v.scalar(&mut s.h_client)?;
        v.scalar(&mut s.h_object)?;
        v.scalar(&mut s.cmd)?;
        match ControlParams::of(s.cmd, s.params_size) {
            ControlParams::Bytes(size) => v.blob(&mut s.params, size, Dir::InOut)?,
            ControlParams::Waiter(Waiter::Register) => {
                v.array::<RegisterWaiter>(&mut s.params, 1, Dir::InOut)?;
            }
            ControlParams::Waiter(Waiter::Unregister) => {
                v.array::<UnregisterWaiter>(&mut s.params, 1, Dir::InOut)?;
            }
            ControlParams::InvalidWaiter => return v.deny(&Refusal::FileInControl),
        }
        v.scalar(&mut s.params_size)?;
        v.scalar(&mut s.status)
    }

    fn selector(s: &Nvos54Parameters) -> Option<u32> {
        Some(s.cmd)
    }
}

/// What the walk of a control carries as its parameters.
enum ControlParams {
    /// The parameters as bytes, which hold no pointer and no file.
    Bytes(u32),
    /// The parameters of a waiter of a semaphore surface, which name an OS event by its file.
    Waiter(Waiter),
    /// Waiter parameters that are not the size of the waiter struct.
    InvalidWaiter,
}

/// The controls of the waiters of a semaphore surface, whose `notificationHandle` the resource
/// manager looks up as the file of an OS event of the client (`semsurfCtrlCmdRegisterWaiter_IMPL`
/// and `semsurfCtrlCmdUnregisterWaiter_IMPL` in `src/nvidia/src/kernel/gpu/mem_mgr/sem_surf.c`).
#[derive(Clone, Copy)]
enum Waiter {
    Register,
    Unregister,
}

impl ControlParams {
    fn of(cmd: u32, size: u32) -> ControlParams {
        let waiter = match cmd {
            NV_SEMAPHORE_SURFACE_CTRL_CMD_REGISTER_WAITER => Some(Waiter::Register),
            NV_SEMAPHORE_SURFACE_CTRL_CMD_UNREGISTER_WAITER => Some(Waiter::Unregister),
            _ => None,
        };
        match waiter {
            Some(waiter) if size == waiter.size() => ControlParams::Waiter(waiter),
            Some(_) => ControlParams::InvalidWaiter,
            None if size > MAX_CONTROL_PARAMS => ControlParams::Bytes(0),
            None => ControlParams::Bytes(size),
        }
    }
}

impl Waiter {
    const fn size(self) -> u32 {
        let size = match self {
            Waiter::Register => size_of::<NvSemaphoreSurfaceCtrlRegisterWaiterParams>(),
            Waiter::Unregister => size_of::<NvSemaphoreSurfaceCtrlUnregisterWaiterParams>(),
        };
        narrow_u32(size as u64)
    }
}

/// The parameters of `NV_SEMAPHORE_SURFACE_CTRL_CMD_REGISTER_WAITER`.
pub(crate) struct RegisterWaiter;

impl Walk for RegisterWaiter {
    type Struct = NvSemaphoreSurfaceCtrlRegisterWaiterParams;

    fn walk<V: Visitor>(
        s: &mut NvSemaphoreSurfaceCtrlRegisterWaiterParams,
        v: &mut V,
    ) -> Result<(), V::Error> {
        v.scalar(&mut s.index)?;
        v.scalar(&mut s.wait_value)?;
        v.scalar(&mut s.new_value)?;
        notification(&mut s.notification_handle, v)
    }
}

/// The parameters of `NV_SEMAPHORE_SURFACE_CTRL_CMD_UNREGISTER_WAITER`.
struct UnregisterWaiter;

impl Walk for UnregisterWaiter {
    type Struct = NvSemaphoreSurfaceCtrlUnregisterWaiterParams;

    fn walk<V: Visitor>(
        s: &mut NvSemaphoreSurfaceCtrlUnregisterWaiterParams,
        v: &mut V,
    ) -> Result<(), V::Error> {
        v.scalar(&mut s.index)?;
        v.scalar(&mut s.wait_value)?;
        notification(&mut s.notification_handle, v)
    }
}

/// The OS event of a waiter by the file of its event, or 0 for none.
fn notification<V: Visitor>(handle: &mut u64, v: &mut V) -> Result<(), V::Error> {
    if *handle == 0 {
        return v.scalar(handle);
    }
    os_event_file(handle, v)
}

/// A field whose low 32 bits hold the file descriptor of an event of [`AllocOsEvent`]: the
/// resource manager takes those bits (`osUserHandleToKernelPtr` in
/// `src/nvidia/arch/nvalloc/unix/src/os.c`), and the walk refuses any other bit.
fn os_event_file<V: Visitor>(field: &mut u64, v: &mut V) -> Result<(), V::Error> {
    let (fd, high) = low_and_high(field);
    v.names(fd, Name::CharacterFile)?;
    v.must_be_zero(high)
}

/// `NV_ESC_RM_ALLOC`, whose parameters of the class the resource manager reads and writes, and
/// which asks for the rights in `p_rights_requested`, each unless its pointer is null. An allocation
/// crosses without flags, whose only one serializes its parameters.
pub(crate) struct Alloc;

impl Walk for Alloc {
    type Struct = Nvos64Parameters;

    fn walk<V: Visitor>(s: &mut Nvos64Parameters, v: &mut V) -> Result<(), V::Error> {
        let Some(params) = class_params(s.h_class) else {
            return v.deny(&Refusal::UnknownClass);
        };
        v.must_be_zero(&s.flags)?;
        v.mutates_session();
        v.scalar(&mut s.h_root)?;
        v.scalar(&mut s.h_object_parent)?;
        v.scalar(&mut s.h_object_new)?;
        v.scalar(&mut s.h_class)?;
        match params {
            Params::Bytes(size) => v.optional_blob(&mut s.p_alloc_parms, size, Dir::InOut)?,
            Params::OsEvent => v.array::<OsEventParams>(&mut s.p_alloc_parms, 1, Dir::InOut)?,
        }
        v.optional_blob(&mut s.p_rights_requested, RIGHTS_SIZE, Dir::In)?;
        v.scalar(&mut s.params_size)?;
        v.scalar(&mut s.status)?;
        v.reserved(&s.bindgen_padding_0)
    }

    fn selector(s: &Nvos64Parameters) -> Option<u32> {
        Some(s.h_class)
    }
}

/// The parameters of an allocation of `NV01_EVENT_OS_EVENT`, whose `data` holds the file of an OS
/// event. The resource manager writes the address of the event in the host kernel over it, which the
/// caller gets back as the file it sent.
pub(crate) struct OsEventParams;

impl Walk for OsEventParams {
    type Struct = Nv0005AllocParameters;

    fn walk<V: Visitor>(s: &mut Nv0005AllocParameters, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.h_parent_client)?;
        v.scalar(&mut s.h_src_resource)?;
        v.scalar(&mut s.h_class)?;
        v.scalar(&mut s.notify_index)?;
        os_event_file(&mut s.data, v)
    }
}

/// The low and the high 32 bits of `value`.
fn low_and_high(value: &mut u64) -> (&mut u32, &mut u32) {
    let [first, second]: &mut [u32; 2] = zerocopy::transmute_mut!(value);
    if cfg!(target_endian = "little") {
        (first, second)
    } else {
        (second, first)
    }
}

/// The size of the rights that an allocation asks for.
const RIGHTS_SIZE: u32 = narrow_u32(size_of::<RsAccessMask>() as u64);

/// `NV_ESC_RM_DUP_OBJECT`, which duplicates an object within one client. The resource manager
/// decides whether a client may duplicate the object of another by the process of the caller, which
/// on the host is one process for every client of the guest.
pub(crate) struct DupObject;

impl Walk for DupObject {
    type Struct = Nvos55Parameters;

    fn walk<V: Visitor>(s: &mut Nvos55Parameters, v: &mut V) -> Result<(), V::Error> {
        if s.h_client != s.h_client_src {
            return v.deny(&Refusal::ForeignClient);
        }
        v.mutates_session();
        v.scalar(&mut s.h_client)?;
        v.scalar(&mut s.h_parent)?;
        v.scalar(&mut s.h_object)?;
        v.scalar(&mut s.h_client_src)?;
        v.scalar(&mut s.h_object_src)?;
        v.scalar(&mut s.flags)?;
        v.scalar(&mut s.status)
    }
}

/// `NV_ESC_RM_MAP_MEMORY_DMA`, which maps memory into a virtual address space of the GPU.
pub(crate) struct MapMemoryDma;

impl Walk for MapMemoryDma {
    type Struct = Nvos46Parameters;

    fn walk<V: Visitor>(s: &mut Nvos46Parameters, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.scalar(&mut s.h_client)?;
        v.scalar(&mut s.h_device)?;
        v.scalar(&mut s.h_dma)?;
        v.scalar(&mut s.h_memory)?;
        v.scalar(&mut s.offset)?;
        v.scalar(&mut s.length)?;
        v.scalar(&mut s.flags)?;
        v.scalar(&mut s.flags2)?;
        v.scalar(&mut s.kind_override)?;
        v.reserved(&s.bindgen_padding_0)?;
        v.scalar(&mut s.dma_offset)?;
        v.scalar(&mut s.status)?;
        v.reserved(&s.bindgen_padding_1)
    }
}

/// `NV_ESC_RM_UNMAP_MEMORY_DMA`.
pub(crate) struct UnmapMemoryDma;

impl Walk for UnmapMemoryDma {
    type Struct = Nvos47Parameters;

    fn walk<V: Visitor>(s: &mut Nvos47Parameters, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.scalar(&mut s.h_client)?;
        v.scalar(&mut s.h_device)?;
        v.scalar(&mut s.h_dma)?;
        v.scalar(&mut s.h_memory)?;
        v.scalar(&mut s.flags)?;
        v.reserved(&s.bindgen_padding_0)?;
        v.scalar(&mut s.dma_offset)?;
        v.scalar(&mut s.size)?;
        v.scalar(&mut s.status)?;
        v.reserved(&s.bindgen_padding_1)
    }
}

/// Walks `fd`, a file descriptor of the caller that names an open device file of the resource
/// manager.
fn device_file<V: Visitor>(fd: &mut c_int, v: &mut V) -> Result<(), V::Error> {
    v.names(zerocopy::transmute_mut!(fd), Name::CharacterFile)
}

/// `NV_ESC_REGISTER_FD`, which links the device file of the call to the control file `ctl_fd`.
pub(crate) struct RegisterFd;

impl Walk for RegisterFd {
    type Struct = NvIoctlRegisterFd;

    fn walk<V: Visitor>(s: &mut NvIoctlRegisterFd, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        device_file(&mut s.ctl_fd, v)
    }
}

/// `NV_ESC_RM_MAP_MEMORY`, which maps memory for the CPU and keeps the mapping with the file `fd`,
/// whose mmap then maps it (`rm_create_mmap_context` in
/// `src/nvidia/arch/nvalloc/unix/src/osapi.c`). The resource manager picks the caching itself.
pub(crate) struct MapMemory;

impl Walk for MapMemory {
    type Struct = NvIoctlNvos33ParametersWithFd;

    fn walk<V: Visitor>(s: &mut NvIoctlNvos33ParametersWithFd, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        let params = &mut s.params;
        v.scalar(&mut params.h_client)?;
        v.scalar(&mut params.h_device)?;
        v.scalar(&mut params.h_memory)?;
        v.reserved(&params.bindgen_padding_0)?;
        v.scalar(&mut params.offset)?;
        v.scalar(&mut params.length)?;
        v.scalar(&mut params.p_linear_address)?;
        v.scalar(&mut params.status)?;
        v.scalar(&mut params.flags)?;
        device_file(&mut s.fd, v)?;
        v.reserved(&s.bindgen_padding_0)
    }
}

/// `NV_ESC_RM_UNMAP_MEMORY`, which ends a mapping of `NV_ESC_RM_MAP_MEMORY` by the address that
/// it returned.
pub(crate) struct UnmapMemory;

impl Walk for UnmapMemory {
    type Struct = Nvos34Parameters;

    fn walk<V: Visitor>(s: &mut Nvos34Parameters, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.scalar(&mut s.h_client)?;
        v.scalar(&mut s.h_device)?;
        v.scalar(&mut s.h_memory)?;
        v.reserved(&s.bindgen_padding_0)?;
        v.scalar(&mut s.p_linear_address)?;
        v.scalar(&mut s.status)?;
        v.scalar(&mut s.flags)
    }
}

/// The classes of `NV_ESC_RM_ALLOC_MEMORY` that cross: the entries of `rmAllocMemoryTable` in
/// `src/nvidia/interface/deprecated/rmapi_deprecated_allocmemory.c` that allocate system memory and
/// read no memory of the caller at `pMemory`.
pub const ALLOC_MEMORY_CLASSES: [u32; 2] = [NV01_MEMORY_SYSTEM, NV01_MEMORY_SYSTEM_DYNAMIC];

/// `NV_ESC_RM_ALLOC_MEMORY`, the allocation of memory of the deprecated interface, which keeps the
/// mapping of new system memory with the file `fd` as [`MapMemory`] does. An allocation of memory
/// of the caller does not cross.
pub(crate) struct AllocMemory;

impl Walk for AllocMemory {
    type Struct = NvIoctlNvos02ParametersWithFd;

    fn walk<V: Visitor>(s: &mut NvIoctlNvos02ParametersWithFd, v: &mut V) -> Result<(), V::Error> {
        let params = &mut s.params;
        if params.h_class == NV01_MEMORY_SYSTEM_OS_DESCRIPTOR {
            return v.deny(&Refusal::CallerMemory);
        }
        if !ALLOC_MEMORY_CLASSES.contains(&params.h_class) {
            return v.deny(&Refusal::UnknownClass);
        }
        v.mutates_session();
        v.scalar(&mut params.h_root)?;
        v.scalar(&mut params.h_object_parent)?;
        v.scalar(&mut params.h_object_new)?;
        v.scalar(&mut params.h_class)?;
        v.scalar(&mut params.flags)?;
        v.reserved(&params.bindgen_padding_0)?;
        v.scalar(&mut params.p_memory)?;
        v.scalar(&mut params.limit)?;
        v.scalar(&mut params.status)?;
        v.reserved(&params.bindgen_padding_1)?;
        device_file(&mut s.fd, v)?;
        v.reserved(&s.bindgen_padding_0)
    }

    fn selector(s: &NvIoctlNvos02ParametersWithFd) -> Option<u32> {
        Some(s.params.h_class)
    }
}

/// `NV_ESC_ALLOC_OS_EVENT`, which adds an event of the client `h_client` to the device file of the
/// call, under the file descriptor `fd` (`allocate_os_event` in
/// `src/nvidia/arch/nvalloc/unix/src/osapi.c`). Its events then come with the reads of
/// [`GetEventData`] on the file of the call, whatever file `fd` names. The resource manager keys the
/// event by `fd` without looking the file up, so the walk refuses a descriptor that names none.
pub(crate) struct AllocOsEvent;

impl Walk for AllocOsEvent {
    type Struct = NvIoctlAllocOsEvent;

    fn walk<V: Visitor>(s: &mut NvIoctlAllocOsEvent, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.scalar(&mut s.h_client)?;
        v.scalar(&mut s.h_device)?;
        v.names(&mut s.fd, Name::CharacterFile)?;
        if s.fd == NO_FILE {
            return v.deny(&Refusal::NoEventFile);
        }
        v.scalar(&mut s.status)
    }
}

/// `NV_ESC_FREE_OS_EVENT`, which removes the event of [`AllocOsEvent`] under the file descriptor
/// `fd` from the device file of the call.
pub(crate) struct FreeOsEvent;

impl Walk for FreeOsEvent {
    type Struct = NvIoctlFreeOsEvent;

    fn walk<V: Visitor>(s: &mut NvIoctlFreeOsEvent, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.scalar(&mut s.h_client)?;
        v.scalar(&mut s.h_device)?;
        v.names(&mut s.fd, Name::CharacterFile)?;
        v.scalar(&mut s.status)
    }
}

/// `NV_ESC_RM_IDLE_CHANNELS`, which idles one channel or a list of `num_channels` channels
/// (`RmDeprecatedIdleChannels` in `src/nvidia/interface/deprecated/rmapi_deprecated_misc.c`). That
/// function allocates as many bytes for each array as the count asks for, so the walk holds an array
/// to [`MAX_CONTROL_PARAMS`], the bound of the resource manager for the parameters of a control.
pub(crate) struct IdleChannels;

impl Walk for IdleChannels {
    type Struct = Nvos30Parameters;

    fn walk<V: Visitor>(s: &mut Nvos30Parameters, v: &mut V) -> Result<(), V::Error> {
        let channel_list = (s.flags >> NVOS30_FLAGS_CHANNEL_SHIFT) & NVOS30_FLAGS_CHANNEL_MASK
            == NVOS30_FLAGS_CHANNEL_LIST;
        let listed = if channel_list { s.num_channels } else { 0 };
        let array_bytes =
            (listed.checked_mul(HANDLE_SIZE)).filter(|bytes| *bytes <= MAX_CONTROL_PARAMS);
        let Some(array_bytes) = array_bytes else {
            return v.deny(&Refusal::OversizedArray);
        };
        v.mutates_session();
        v.scalar(&mut s.h_client)?;
        v.scalar(&mut s.h_device)?;
        v.scalar(&mut s.h_channel)?;
        v.scalar(&mut s.num_channels)?;
        v.optional_blob(&mut s.ph_clients, array_bytes, Dir::In)?;
        v.optional_blob(&mut s.ph_devices, array_bytes, Dir::In)?;
        v.optional_blob(&mut s.ph_channels, array_bytes, Dir::In)?;
        v.scalar(&mut s.flags)?;
        v.scalar(&mut s.timeout)?;
        v.scalar(&mut s.status)?;
        v.reserved(&s.bindgen_padding_0)
    }
}

/// The size of a handle in the arrays of [`IdleChannels`].
const HANDLE_SIZE: u32 = narrow_u32(size_of::<Nvhandle>() as u64);

/// `NV_ESC_RM_VID_HEAP_CONTROL`, which forwards the functions of `rmVidHeapControlTable` in
/// `src/nvidia/interface/deprecated/rmapi_deprecated_vidheapctrl.c` whose parameters lie inline in
/// `data`. `NVOS32_FUNCTION_ALLOC_OS_DESCRIPTOR` takes memory of the caller at an address, and
/// `NVOS32_FUNCTION_HW_ALLOC` takes the pointers `bindResultFunc` and `pHandle`.
pub(crate) struct VidHeapControl;

impl Walk for VidHeapControl {
    type Struct = Nvos32Parameters;

    fn walk<V: Visitor>(s: &mut Nvos32Parameters, v: &mut V) -> Result<(), V::Error> {
        match s.function {
            NVOS32_FUNCTION_ALLOC_OS_DESCRIPTOR => return v.deny(&Refusal::CallerMemory),
            NVOS32_FUNCTION_HW_ALLOC => return v.deny(&Refusal::PointerInEscape),
            NVOS32_FUNCTION_ALLOC_SIZE
            | NVOS32_FUNCTION_ALLOC_SIZE_RANGE
            | NVOS32_FUNCTION_ALLOC_TILED_PITCH_HEIGHT
            | NVOS32_FUNCTION_FREE
            | NVOS32_FUNCTION_INFO
            | NVOS32_FUNCTION_RELEASE_COMPR
            | NVOS32_FUNCTION_REACQUIRE_COMPR
            | NVOS32_FUNCTION_GET_MEM_ALIGNMENT
            | NVOS32_FUNCTION_HW_FREE => {}
            _ => return v.deny(&Refusal::UnknownFunction),
        }
        v.mutates_session();
        v.scalar(&mut s.h_root)?;
        v.scalar(&mut s.h_object_parent)?;
        v.scalar(&mut s.function)?;
        v.scalar(&mut s.h_va_space)?;
        v.scalar(&mut s.ivc_heap_number)?;
        v.reserved(&s.bindgen_padding_0)?;
        v.scalar(&mut s.status)?;
        v.scalar(&mut s.total)?;
        v.scalar(&mut s.free)?;
        v.scalar(&mut s.data.bindgen_union_field)
    }

    fn selector(s: &Nvos32Parameters) -> Option<u32> {
        Some(s.function)
    }
}

/// `NV_ESC_RM_ALLOC_CONTEXT_DMA2`.
pub(crate) struct AllocContextDma2;

impl Walk for AllocContextDma2 {
    type Struct = Nvos39Parameters;

    fn walk<V: Visitor>(s: &mut Nvos39Parameters, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.scalar(&mut s.h_object_parent)?;
        v.scalar(&mut s.h_sub_device)?;
        v.scalar(&mut s.h_object_new)?;
        v.scalar(&mut s.h_class)?;
        v.scalar(&mut s.flags)?;
        v.scalar(&mut s.selector)?;
        v.scalar(&mut s.h_memory)?;
        v.reserved(&s.bindgen_padding_0)?;
        v.scalar(&mut s.offset)?;
        v.scalar(&mut s.limit)?;
        v.scalar(&mut s.status)?;
        v.reserved(&s.bindgen_padding_1)
    }
}

/// `NV_ESC_RM_BIND_CONTEXT_DMA`.
pub(crate) struct BindContextDma;

impl Walk for BindContextDma {
    type Struct = Nvos49Parameters;

    fn walk<V: Visitor>(s: &mut Nvos49Parameters, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.scalar(&mut s.h_client)?;
        v.scalar(&mut s.h_channel)?;
        v.scalar(&mut s.h_ctx_dma)?;
        v.scalar(&mut s.status)
    }
}

/// `NV_ESC_RM_GET_EVENT_DATA`, which takes the oldest event of the device file of the call and
/// writes it to `p_event`, only if the file has one (`get_os_event_data` in
/// `src/nvidia/arch/nvalloc/unix/src/osapi.c`): the bytes there cross both ways, so that they stay
/// as they are without an event.
pub(crate) struct GetEventData;

impl Walk for GetEventData {
    type Struct = Nvos41Parameters;

    fn walk<V: Visitor>(s: &mut Nvos41Parameters, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.blob(&mut s.p_event, EVENT_SIZE, Dir::InOut)?;
        v.scalar(&mut s.more_events)?;
        v.scalar(&mut s.status)
    }
}

/// The size of an event that [`GetEventData`] writes.
const EVENT_SIZE: u32 = narrow_u32(size_of::<Nvunixevent>() as u64);
