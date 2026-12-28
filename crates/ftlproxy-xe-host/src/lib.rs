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
use ftlproxy_host_driver::{
    FileCall, HostDriver, Node, SessionCall, UserFenceWait, call, on_render,
};
use ftlproxy_log::{CountedClass, CountedEngine};
use ftlproxy_uapi_xe::{DRM_IOCTL_XE_GEM_MMAP_OFFSET, DrmXeGemMmapOffset};
use ftlproxy_wire::Errno;
use serde_json::Value;

use bind::{BindFence, UserptrBinder};
use wait::Waiting;

mod bind;
pub mod commands;
mod copy;
mod guest_bind;
pub mod policy;
pub mod query;
pub mod queue;
mod quirk;
mod region;
pub mod register;
mod sweep;
mod wait;

#[derive(Clone, Copy, Debug, Default)]
pub struct XeHost;

impl HostDriver for XeHost {
    fn mmap_offset(&self, node: &dyn Node, handle: u32) -> Result<u64, Errno> {
        let mut offset = DrmXeGemMmapOffset {
            handle,
            ..Default::default()
        };
        // SAFETY: the ioctl is the only way to the offset of an object. The struct is the one of
        // the command, xe rejects an extension, and the rest are a handle, flags and the offset
        // that it returns, so the kernel follows no pointer.
        unsafe { call(node, DRM_IOCTL_XE_GEM_MMAP_OFFSET, &mut offset) }?;
        Ok(offset.offset)
    }

    fn user_fence_wait(
        &self,
        addr: u64,
        condition: Condition,
        queue: Option<u32>,
    ) -> Result<Arc<dyn UserFenceWait>, Errno> {
        Ok(Arc::new(Waiting::new(addr, condition, queue)))
    }

    fn counted_engine(&self, name: &str) -> CountedEngine {
        let class = match name {
            "rcs" => Some(EngineClass::Render),
            "bcs" => Some(EngineClass::Copy),
            "vcs" => Some(EngineClass::VideoDecode),
            "vecs" => Some(EngineClass::VideoEnhance),
            "ccs" => Some(EngineClass::Compute),
            _ => None,
        };
        (class.and_then(|class| CountedClass::try_from(class).ok())).map_or_else(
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

    fn bind_completion(&self, queue: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno> {
        Ok(Box::new(BindFence::new(queue)))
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
        query: &mut FileCall<'_>,
    ) -> Result<Option<NonZeroU64>, RegionSizeError> {
        region::shared_region_size(&mut on_render(query))
    }

    fn queue_banned(&self, node: &dyn Node, handle: u32) -> Result<bool, Errno> {
        queue::banned(handle, |cmd, ban| {
            // SAFETY: the ioctl is the only way to the ban property of a queue, and the struct is
            // the one of the command. xe reads no extension (`xe_exec_queue_get_property_ioctl`
            // in `xe_exec_queue.c` of Linux 7.2.9), and the rest are an id, a property and the
            // value that it returns, so the kernel follows no pointer.
            unsafe { call(node, cmd, ban) }
        })
    }
}

impl GuestBindRewrite for XeHost {
    fn rewrite_guest_bind(
        &self,
        args: &[u8],
        segments: &[u8],
        objects: &mut dyn GuestRamObjects,
    ) -> Result<RewrittenBind, Errno> {
        guest_bind::rewrite(args, segments, objects)
    }
}

impl SweepReport for XeHost {
    fn report_sweep(&self, calls: &[Recorded]) -> Result<Value, serde_json::Error> {
        sweep::report::report(calls)
    }

    fn guest_rewritten(&self, report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
        sweep::report::guest_rewritten(report)
    }
}

#[cfg(test)]
mod tests;
