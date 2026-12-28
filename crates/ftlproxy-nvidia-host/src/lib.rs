// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ftlproxy_core::driver::Condition;
use ftlproxy_host_driver::bind::{
    BindCompletion, GuestBindRewrite, GuestRamObjects, MemoryBindError, MemoryBinder, RewrittenBind,
};
use ftlproxy_host_driver::character::CharacterFileUnknown;
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_host_driver::sweep::{JsonPointer, Recorded, SweepReport};
use ftlproxy_host_driver::{FileCall, HostDriver, Node, SessionCall, UserFenceWait, call};
use ftlproxy_log::CountedEngine;
use ftlproxy_uapi_nvidia::{
    DRM_IOCTL_NVIDIA_GEM_MAP_OFFSET, DRM_IOCTL_NVIDIA_GET_DEV_INFO, DrmNvidiaGemMapOffsetParams,
    DrmNvidiaGetDevInfoParams,
};
use ftlproxy_wire::Errno;
use serde_json::Value;

mod files;
pub mod policy;
mod region;
pub mod register;
mod sweep;

/// The host half of nvidia-open. Its work runs on channels that the resource manager gives the
/// guest, so the host has no fences, queues or binds of its own for it.
#[derive(Clone, Copy, Debug, Default)]
pub struct NvidiaHost;

impl HostDriver for NvidiaHost {
    fn mmap_offset(&self, node: &dyn Node, handle: u32) -> Result<u64, Errno> {
        let mut params = DrmNvidiaGemMapOffsetParams {
            handle,
            ..Default::default()
        };
        // SAFETY: the ioctl is the only way to the mmap offset of an object. The struct is the
        // one of the command, and the kernel reads only its handle and writes its offset, so it
        // follows no pointer.
        unsafe { call(node, DRM_IOCTL_NVIDIA_GEM_MAP_OFFSET, &mut params) }?;
        Ok(params.offset)
    }

    fn user_fence_wait(
        &self,
        _: u64,
        _: Condition,
        _: Option<u32>,
    ) -> Result<Arc<dyn UserFenceWait>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn counted_engine(&self, name: &str) -> CountedEngine {
        CountedEngine::Unknown(name.to_owned())
    }

    fn memory_binder(&self, _: &Arc<dyn Node>) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
        Err(MemoryBindError::NoCoherentMapping)
    }

    fn bind_completion(&self, _: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn copy_engine(&self, _: &Arc<dyn Node>) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
        Ok(None)
    }

    fn sweep(&self, call: &mut SessionCall<'_>) {
        sweep::run(call);
    }

    fn shared_region_size(
        &self,
        query: &mut FileCall<'_>,
    ) -> Result<Option<NonZeroU64>, RegionSizeError> {
        region::shared_region_size(query)
    }

    fn queue_banned(&self, _: &dyn Node, _: u32) -> Result<bool, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    /// `nvidia`, the PCI driver of nvidia-open (`nv_pci_driver` in `kernel-open/nvidia/nv-pci.c`).
    fn character_driver(&self) -> Option<&'static str> {
        Some("nvidia")
    }

    fn check_release(&self) -> Result<(), CharacterFileUnknown> {
        files::DriverFiles::running().check_release()
    }

    fn character_file(&self, index: u8, render: &Path) -> Result<PathBuf, CharacterFileUnknown> {
        files::DriverFiles::running().character_file(index, render)
    }

    /// The `gpu_id` of `DRM_IOCTL_NVIDIA_GET_DEV_INFO`, by which `NV_ESC_CARD_INFO` lists the GPU
    /// and `NV_ESC_ATTACH_GPUS_TO_FD` names it.
    fn gpu(&self, render: &dyn Node) -> Result<Option<u32>, Errno> {
        let mut info = DrmNvidiaGetDevInfoParams::default();
        // SAFETY: the ioctl is the only way to the id of the GPU. The struct is the one of the
        // command, whose fields hold no pointer, so the kernel follows none.
        unsafe { call(render, DRM_IOCTL_NVIDIA_GET_DEV_INFO, &mut info) }?;
        Ok(Some(info.gpu_id))
    }
}

impl GuestBindRewrite for NvidiaHost {
    /// Fails with `EOPNOTSUPP`: no walk of nvidia-open binds memory.
    fn rewrite_guest_bind(
        &self,
        _: &[u8],
        _: &[u8],
        _: &mut dyn GuestRamObjects,
    ) -> Result<RewrittenBind, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

impl SweepReport for NvidiaHost {
    fn report_sweep(&self, calls: &[Recorded]) -> Result<Value, serde_json::Error> {
        sweep::report(calls)
    }

    fn guest_rewritten(&self, report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
        sweep::guest_rewritten(report)
    }
}

#[cfg(test)]
mod tests;
