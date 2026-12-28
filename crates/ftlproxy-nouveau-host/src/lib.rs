// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::sync::Arc;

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
use ftlproxy_log::CountedEngine;
use ftlproxy_uapi_nouveau::{DRM_IOCTL_NOUVEAU_GEM_INFO, DrmNouveauGemInfo};
use ftlproxy_wire::Errno;
use serde_json::Value;

mod guest_bind;
pub mod policy;
mod region;
pub mod register;
mod sweep;

/// The host half of nouveau. Its work signals syncobjs only, and binds complete on the default
/// bind queue of the VM of the file, so it has no waits for user fences and no completions of
/// binds of its own. nouveau maps no memory of a process into a VM, so it binds no guest RAM.
#[derive(Clone, Copy, Debug, Default)]
pub struct NouveauHost;

impl HostDriver for NouveauHost {
    fn mmap_offset(&self, node: &dyn Node, handle: u32) -> Result<u64, Errno> {
        let mut info = DrmNouveauGemInfo {
            handle,
            ..Default::default()
        };
        // SAFETY: the ioctl is the only way to the mmap offset of an object. The struct is the
        // one of the command, and the kernel reads only its handle and writes the rest, so it
        // follows no pointer.
        unsafe { call(node, DRM_IOCTL_NOUVEAU_GEM_INFO, &mut info) }?;
        Ok(info.map_handle)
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
        region::shared_region_size(&mut on_render(query))
    }

    fn queue_banned(&self, _: &dyn Node, _: u32) -> Result<bool, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

impl GuestBindRewrite for NouveauHost {
    fn rewrite_guest_bind(
        &self,
        args: &[u8],
        segments: &[u8],
        objects: &mut dyn GuestRamObjects,
    ) -> Result<RewrittenBind, Errno> {
        guest_bind::rewrite(args, segments, objects)
    }
}

impl SweepReport for NouveauHost {
    fn report_sweep(&self, calls: &[Recorded]) -> Result<Value, serde_json::Error> {
        sweep::report::report(calls)
    }

    fn guest_rewritten(&self, report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
        sweep::report::guest_rewritten(report)
    }
}

#[cfg(test)]
mod tests;
