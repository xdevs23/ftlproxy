// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::sync::Arc;

use ftlproxy_core::EngineClass;
use ftlproxy_core::driver::Condition;
use ftlproxy_host_driver::bind::{
    BindCompletion, GuestBindRewrite, GuestRamObjects, MemoryBindError, MemoryBinder, RewrittenBind,
};
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_host_driver::sweep::{JsonPointer, Recorded, SweepReport};
use ftlproxy_host_driver::{HostDriver, Node, SessionCall, UserFenceWait, call};
use ftlproxy_log::{CountedClass, CountedEngine};
use ftlproxy_uapi_amdgpu::{
    DRM_IOCTL_AMDGPU_GEM_MMAP, DrmAmdgpuGemMmap, DrmAmdgpuGemMmapIn, DrmAmdgpuGemMmapOut,
    DrmAmdgpuGemVa,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ObjectId;
use serde_json::Value;
use zerocopy::FromBytes;

use bind::UserptrBinder;

mod bind;
mod copy;
pub mod policy;
mod region;
pub mod register;
mod sweep;

#[derive(Clone, Copy, Debug, Default)]
pub struct AmdgpuHost;

impl HostDriver for AmdgpuHost {
    fn mmap_offset(&self, node: &dyn Node, handle: u32) -> Result<u64, Errno> {
        let mut mmap = DrmAmdgpuGemMmap::default();
        let input: &mut DrmAmdgpuGemMmapIn = zerocopy::transmute_mut!(&mut mmap);
        *input = DrmAmdgpuGemMmapIn { handle, pad: 0 };
        // SAFETY: the ioctl is the only way to the mmap offset of an object. The struct is the
        // one of the command and carries only a handle and zero padding, so the kernel follows no
        // pointer.
        unsafe { call(node, DRM_IOCTL_AMDGPU_GEM_MMAP, &mut mmap) }?;
        let out: &DrmAmdgpuGemMmapOut = zerocopy::transmute_ref!(&mmap);
        Ok(out.addr_ptr)
    }

    fn user_fence_wait(
        &self,
        _addr: u64,
        _condition: Condition,
        _queue: Option<u32>,
    ) -> Result<Arc<dyn UserFenceWait>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn counted_engine(&self, name: &str) -> CountedEngine {
        let class = match name {
            "gfx" => Some(EngineClass::Render),
            "compute" => Some(EngineClass::Compute),
            "dma" => Some(EngineClass::Copy),
            "dec" => Some(EngineClass::VideoDecode),
            "vpe" => Some(EngineClass::VideoEnhance),
            _ => None,
        };
        class
            .and_then(|class| CountedClass::try_from(class).ok())
            .map_or_else(
                || CountedEngine::Unknown(name.to_owned()),
                CountedEngine::Class,
            )
    }

    fn memory_binder(
        &self,
        node: &Arc<dyn Node>,
    ) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
        Ok(Box::new(UserptrBinder::new(node)))
    }

    fn bind_completion(&self, _queue: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn copy_engine(
        &self,
        node: &Arc<dyn Node>,
    ) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
        copy::open(node).map_err(CopyFailure::from)
    }

    fn sweep(&self, call: &mut SessionCall<'_>) {
        sweep::run(call);
    }

    fn shared_region_size(
        &self,
        call: &mut SessionCall<'_>,
    ) -> Result<Option<NonZeroU64>, RegionSizeError> {
        region::shared_region_size(call)
    }

    fn queue_banned(&self, _node: &dyn Node, _handle: u32) -> Result<bool, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

impl GuestBindRewrite for AmdgpuHost {
    fn rewrite_guest_bind(
        &self,
        args: &[u8],
        segments: &[u8],
        objects: &mut dyn GuestRamObjects,
    ) -> Result<RewrittenBind, Errno> {
        let va = DrmAmdgpuGemVa::read_from_bytes(args).map_err(|_| Errno::EINVAL)?;
        if ObjectId::new(va.handle).is_some_and(|id| objects.is_in_guest_ram(id)) {
            return Err(Errno::EOPNOTSUPP);
        }
        let end = va
            .va_address
            .checked_add(va.map_size)
            .ok_or(Errno::EINVAL)?;
        objects.unmap(va.va_address..end);
        objects.finish_operation()?;
        Ok(RewrittenBind {
            args: args.to_vec(),
            segments: segments.to_vec(),
        })
    }
}

impl SweepReport for AmdgpuHost {
    fn report_sweep(&self, calls: &[Recorded]) -> Value {
        sweep::report::report(calls)
    }

    fn guest_rewritten(&self, report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
        sweep::report::guest_rewritten(report)
    }
}

#[cfg(test)]
mod tests;
