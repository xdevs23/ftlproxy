// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The meaning of the nouveau uAPI that NVK uses: the walks of the argument structs, and
//! [`Nouveau`], the registry of the ioctls that cross to the host. The module [`guest`]
//! implements [`ftlproxy_core::driver::Driver`], with which the guest forwards the ioctls of a
//! driver, for [`Nouveau`].
//!
//! The walks follow `drivers/gpu/drm/nouveau` of Linux 7.3.5, read 2026-12-17, and differ from it in
//! two ways. Every padding field and every flag bit that the kernel does not know must be 0, also
//! where nouveau ignores it, since a later kernel may give it a meaning. And the walks check the
//! arguments of a call before the state of its file: a `VM_BIND` or `EXEC` with a bad argument on a
//! file without `VM_INIT` fails with the error of the argument, where the kernel fails it with
//! `ENOSYS`.

#![no_std]
#![forbid(unsafe_code)]

use ftlproxy_core::character::{CharacterDevice, CharacterDevices, NoCharacterDevices};
use ftlproxy_core::drm::GemClose;
use ftlproxy_core::walk::{Completion, Feature, Ioctl, Registry, Rule, Visitor};
use ftlproxy_core::{DrmName, EngineClass};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi_nouveau::nvif::DRM_IOCTL_NOUVEAU_NVIF;
use ftlproxy_uapi_nouveau::{
    DRM_IOCTL_NOUVEAU_CHANNEL_ALLOC, DRM_IOCTL_NOUVEAU_CHANNEL_FREE, DRM_IOCTL_NOUVEAU_EXEC,
    DRM_IOCTL_NOUVEAU_GEM_CPU_FINI, DRM_IOCTL_NOUVEAU_GEM_CPU_PREP, DRM_IOCTL_NOUVEAU_GEM_INFO,
    DRM_IOCTL_NOUVEAU_GEM_NEW, DRM_IOCTL_NOUVEAU_GET_ZCULL_INFO, DRM_IOCTL_NOUVEAU_GETPARAM,
    DRM_IOCTL_NOUVEAU_VM_BIND, DRM_IOCTL_NOUVEAU_VM_INIT, NOUVEAU_FIFO_ENGINE_BSP,
    NOUVEAU_FIFO_ENGINE_CE, NOUVEAU_FIFO_ENGINE_GR, NOUVEAU_FIFO_ENGINE_NVDEC,
    NOUVEAU_FIFO_ENGINE_PPP, NOUVEAU_FIFO_ENGINE_VP,
};
use ftlproxy_wire::Errno;

pub mod channel;
pub mod exec;
pub mod gem;
pub mod guest;
pub mod nr;
pub mod nvif;
pub mod param;
pub mod register;
pub mod sync;
pub mod vm;

/// The name of the DRM driver of the host whose uAPI this crate describes, as
/// `DRM_IOCTL_VERSION` reports it. Mesa chooses NVK by it.
pub const DRIVER_NAME: &str = "nouveau";

/// `PAGE_SIZE` of the kernel on x86-64: the size of the notifier object that
/// `nouveau_abi16_ioctl_channel_alloc` creates, and the size to which `nouveau_bo_fixup_align` in
/// `drivers/gpu/drm/nouveau/nouveau_bo.c` rounds every object at least.
pub(crate) const PAGE_SIZE: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    UnknownParam,
    UnknownDomain,
    ObjectSize,
    UnknownFlag,
    UnknownOperation,
    UnknownWaitType,
    UnknownSignalType,
    SyncsOfSynchronousBind,
    UserFenceSignal,
    UnknownNvifType,
}

impl Rule for Refusal {
    fn errno(&self) -> Errno {
        match self {
            // `sync_find_fence` in drivers/gpu/drm/nouveau/nouveau_sched.c of Linux 7.3.5 fails a
            // wait on a sync of unknown type with EOPNOTSUPP, checked 2026-12-18.
            Refusal::UnknownWaitType => Errno::EOPNOTSUPP,
            _ => Errno::EINVAL,
        }
    }
}

/// A use of the nouveau uAPI, which a walk reports for the policy of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// A parameter of `GETPARAM`.
    Param(u64),
    /// A memory domain bit of `GEM_NEW`.
    GemDomain(u32),
    /// The engine that `CHANNEL_ALLOC` asks for.
    ChannelEngine(u32),
}

impl Feature for Use {
    fn errno(&self) -> Errno {
        match self {
            // `nouveau_abi16_ioctl_channel_alloc` in drivers/gpu/drm/nouveau/nouveau_abi16.c of
            // Linux 7.3.5 fails an engine that it does not know with ENOSYS, checked 2026-12-18.
            Use::ChannelEngine(_) => Errno::ENOSYS,
            Use::Param(_) | Use::GemDomain(_) => Errno::EINVAL,
        }
    }
}

/// The registry of the nouveau ioctls that cross to the host, and of `DRM_IOCTL_GEM_CLOSE` of the
/// DRM core for the objects that nouveau creates.
#[derive(Clone, Copy, Debug, Default)]
pub struct Nouveau;

impl DrmName for Nouveau {
    const DRM_NAME: &'static str = DRIVER_NAME;
}

impl CharacterDevices for Nouveau {
    type Registry = NoCharacterDevices;

    const CHARACTER_DEVICES: &'static [CharacterDevice<NoCharacterDevices>] = &[];
}

impl Registry for Nouveau {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        [
            Ioctl::new::<param::GetParam, DRM_IOCTL_NOUVEAU_GETPARAM>(),
            Ioctl::new::<channel::ChannelAlloc, DRM_IOCTL_NOUVEAU_CHANNEL_ALLOC>(),
            Ioctl::new::<channel::ChannelFree, DRM_IOCTL_NOUVEAU_CHANNEL_FREE>(),
            Ioctl::caller_sized::<nvif::Nvif, DRM_IOCTL_NOUVEAU_NVIF>(),
            Ioctl::new::<vm::VmInit, DRM_IOCTL_NOUVEAU_VM_INIT>(),
            Ioctl::new::<vm::VmBind, DRM_IOCTL_NOUVEAU_VM_BIND>(),
            Ioctl::new::<exec::Exec, DRM_IOCTL_NOUVEAU_EXEC>(),
            Ioctl::new::<param::GetZcullInfo, DRM_IOCTL_NOUVEAU_GET_ZCULL_INFO>(),
            Ioctl::new::<gem::GemNew, DRM_IOCTL_NOUVEAU_GEM_NEW>(),
            Ioctl::new::<gem::CpuPrep, DRM_IOCTL_NOUVEAU_GEM_CPU_PREP>(),
            Ioctl::new::<gem::CpuFini, DRM_IOCTL_NOUVEAU_GEM_CPU_FINI>(),
            Ioctl::new::<gem::GemInfo, DRM_IOCTL_NOUVEAU_GEM_INFO>(),
            Ioctl::new::<GemClose, DRM_IOCTL_GEM_CLOSE>(),
        ]
        .into_iter()
        .find(|ioctl| ioctl.nr() == nr)
    }

    fn file_vm(&self) -> Option<Completion> {
        Some(Completion::Syncobj)
    }
}

/// The class of the engine that `CHANNEL_ALLOC` numbers `engine`.
#[must_use]
pub fn engine_class(engine: u32) -> EngineClass {
    match engine {
        NOUVEAU_FIFO_ENGINE_GR => EngineClass::Render,
        NOUVEAU_FIFO_ENGINE_CE => EngineClass::Copy,
        NOUVEAU_FIFO_ENGINE_VP
        | NOUVEAU_FIFO_ENGINE_PPP
        | NOUVEAU_FIFO_ENGINE_BSP
        | NOUVEAU_FIFO_ENGINE_NVDEC => EngineClass::VideoDecode,
        _ => EngineClass::Unknown(u16::try_from(engine).unwrap_or(u16::MAX)),
    }
}

#[cfg(test)]
mod tests;
