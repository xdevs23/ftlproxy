// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The escapes that `nvidia_ioctl` in `kernel-open/nvidia/nv.c` serves itself, before the
//! resource manager.

use ftlproxy_core::walk::{Name, PayloadWalk, Rule, Visitor, Walk};
use ftlproxy_uapi_nvidia::rm::{
    NvIoctlCardInfo, NvIoctlQueryDeviceIntr, NvIoctlRmApiVersion, NvIoctlStatusCode,
    NvIoctlWaitOpenComplete,
};

use crate::Refusal;

/// `NV_ESC_CARD_INFO`, whose array of cards the kernel fills. It lists every GPU of the host, of
/// which the guest presents one.
pub(crate) struct CardInfo;

impl Walk for CardInfo {
    type Struct = NvIoctlCardInfo;

    fn walk<V: Visitor>(s: &mut NvIoctlCardInfo, v: &mut V) -> Result<(), V::Error> {
        v.scalar(s)
    }
}

impl PayloadWalk for CardInfo {
    fn check_payload(_: &NvIoctlCardInfo, payload: &[u8]) -> Result<(), &'static dyn Rule> {
        whole_elements::<NvIoctlCardInfo>(payload)
    }
}

/// `NV_ESC_ATTACH_GPUS_TO_FD`, an array of the ids of the GPUs that the file keeps open, each of
/// which the driver opens whether or not the caller may open its device file, skipping the id 0
/// (`nvidia_ioctl` in `kernel-open/nvidia/nv.c`).
pub(crate) struct AttachGpus;

/// The id that names no GPU in [`AttachGpus`].
const NO_GPU: u32 = 0;

impl Walk for AttachGpus {
    type Struct = u32;

    fn walk<V: Visitor>(s: &mut u32, v: &mut V) -> Result<(), V::Error> {
        v.mutates_session();
        v.names(s, Name::Gpu { absent: NO_GPU })
    }
}

impl PayloadWalk for AttachGpus {
    fn check_payload(_: &u32, payload: &[u8]) -> Result<(), &'static dyn Rule> {
        whole_elements::<u32>(payload)
    }

    fn walk_payload<V: Visitor>(payload: &mut [u8], v: &mut V) -> Result<(), V::Error> {
        let (elements, _) = payload.as_chunks_mut::<{ size_of::<u32>() }>();
        for element in elements {
            let mut gpu = u32::from_ne_bytes(*element);
            Self::walk(&mut gpu, v)?;
            *element = gpu.to_ne_bytes();
        }
        v.payload(payload)
    }
}

/// The array escapes take a whole number of elements (`nvidia_ioctl` in `kernel-open/nvidia/nv.c`).
fn whole_elements<T>(payload: &[u8]) -> Result<(), &'static dyn Rule> {
    if payload.len().is_multiple_of(size_of::<T>()) {
        Ok(())
    } else {
        Err(&Refusal::PartialElement)
    }
}

/// `NV_ESC_CHECK_VERSION_STR`, with which userspace checks that it and the kernel are of one
/// release.
pub(crate) struct CheckVersion;

impl Walk for CheckVersion {
    type Struct = NvIoctlRmApiVersion;

    fn walk<V: Visitor>(s: &mut NvIoctlRmApiVersion, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.cmd)?;
        v.scalar(&mut s.reply)?;
        v.scalar(&mut s.version_string)
    }
}

/// `NV_ESC_WAIT_OPEN_COMPLETE`, which waits until the GPU of the file is open.
pub(crate) struct WaitOpenComplete;

impl Walk for WaitOpenComplete {
    type Struct = NvIoctlWaitOpenComplete;

    fn walk<V: Visitor>(s: &mut NvIoctlWaitOpenComplete, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.rc)?;
        v.scalar(&mut s.adapter_status)
    }
}

/// `NV_ESC_STATUS_CODE`, which reads the status of the GPU at a PCI location of the host.
pub(crate) struct StatusCode;

impl Walk for StatusCode {
    type Struct = NvIoctlStatusCode;

    fn walk<V: Visitor>(s: &mut NvIoctlStatusCode, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.domain)?;
        v.scalar(&mut s.bus)?;
        v.scalar(&mut s.slot)?;
        v.reserved(&s.bindgen_padding_0)?;
        v.scalar(&mut s.status)
    }
}

/// `NV_ESC_QUERY_DEVICE_INTR`, whose fields the kernel writes.
pub(crate) struct QueryDeviceIntr;

impl Walk for QueryDeviceIntr {
    type Struct = NvIoctlQueryDeviceIntr;

    fn walk<V: Visitor>(s: &mut NvIoctlQueryDeviceIntr, v: &mut V) -> Result<(), V::Error> {
        v.scalar(s)
    }
}
