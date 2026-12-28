// SPDX-License-Identifier: GPL-3.0-only

//! The host half of the stand-in driver: its binds of the host into the VM of the file, and the
//! rewrite of the binds of objects in guest RAM.

use std::num::NonZeroU64;
use std::ops::Range as Span;
use std::sync::Arc;

use ftlproxy_core::driver::Condition;
use ftlproxy_core::walk::Completion;
use ftlproxy_host_driver::bind::{
    BindCompletion, BindError, GuestBindRewrite, GuestRamObjects, MemoryBindError, MemoryBinder,
    MemoryMap, RewrittenBind,
};
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_host_driver::{FileCall, HostDriver, Node, SessionCall, UserFenceWait, call};
use ftlproxy_log::CountedEngine;
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::session::{ObjectId, SessionVm};
use zerocopy::{FromBytes, IntoBytes};

use crate::StandIn;
use crate::uapi::{IOCTL_VA, VA_OP_MAP, VA_OP_MAP_MEMORY, VA_OP_UNMAP, Va, VaOp};

impl HostDriver for StandIn {
    fn mmap_offset(&self, _: &dyn Node, _: u32) -> Result<u64, Errno> {
        Err(Errno::EOPNOTSUPP)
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

    fn memory_binder(
        &self,
        node: &Arc<dyn Node>,
    ) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
        Ok(Box::new(StandInBinder {
            node: node.clone(),
            file_vm: self.file_vm,
        }))
    }

    fn bind_completion(&self, _: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn copy_engine(&self, _: &Arc<dyn Node>) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
        Ok(None)
    }

    fn sweep(&self, _: &mut SessionCall<'_>) {}

    fn shared_region_size(
        &self,
        _: &mut FileCall<'_>,
    ) -> Result<Option<NonZeroU64>, RegionSizeError> {
        Ok(None)
    }

    fn queue_banned(&self, _: &dyn Node, _: u32) -> Result<bool, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

struct StandInBinder {
    node: Arc<dyn Node>,
    file_vm: Option<Completion>,
}

impl MemoryBinder for StandInBinder {
    fn bind(&mut self, _: SessionVm, _: &[MemoryMap]) -> Result<(), MemoryBindError> {
        Err(MemoryBindError::NoCoherentMapping)
    }

    fn unbind(&mut self, vm: SessionVm, spans: &[Span<u64>]) -> Result<(), BindError> {
        if vm != SessionVm::OfFile || self.file_vm.is_none() {
            return Err(BindError::Refused(Errno::EINVAL));
        }
        let ops: Vec<VaOp> = spans
            .iter()
            .map(|span| VaOp {
                op: VA_OP_UNMAP,
                addr: span.start,
                range: span.end - span.start,
                ..VaOp::default()
            })
            .collect();
        let mut va = Va {
            num_ops: u32::try_from(ops.len()).map_err(|_| BindError::TooManyOperations)?,
            pad: 0,
            ops: ops.as_ptr().addr() as u64,
        };
        // SAFETY: an ioctl takes its argument struct by pointer, which no safe call issues. `va`
        // is the struct of the command, and its pointer points to its `num_ops` operations in
        // `ops`, which unmap and lives until after the ioctl returns.
        unsafe { call(&*self.node, IOCTL_VA, &mut va) }.map_err(BindError::Refused)
    }
}

impl GuestBindRewrite for StandIn {
    fn rewrite_guest_bind(
        &self,
        args: &[u8],
        segments: &[u8],
        objects: &mut dyn GuestRamObjects,
    ) -> Result<RewrittenBind, Errno> {
        let mut va = Va::read_from_bytes(args).map_err(|_| Errno::EINVAL)?;
        let mut rewritten = Vec::new();
        for op in operations(&va, segments)? {
            rewritten.extend(rewrite_operation(op, objects)?);
            objects.finish_operation()?;
        }
        va.num_ops = u32::try_from(rewritten.len()).map_err(|_| Errno::EINVAL)?;
        let mut segments = Vec::new();
        if !rewritten.is_empty() {
            segment::append(&mut segments, rewritten.as_bytes()).map_err(|_| Errno::ENOMEM)?;
        }
        Ok(RewrittenBind::Ioctl {
            args: va.as_bytes().to_vec(),
            segments,
        })
    }
}

fn operations(va: &Va, segments: &[u8]) -> Result<Vec<VaOp>, Errno> {
    if va.num_ops == 0 {
        return Ok(Vec::new());
    }
    let mut segments = segments.to_vec();
    let mut list = Segments::new(&mut segments);
    let bytes = list
        .next()
        .ok_or(Errno::EINVAL)?
        .map_err(|_| Errno::EINVAL)?;
    let (ops, rest) = bytes.as_chunks::<{ size_of::<VaOp>() }>();
    if ops.len() != va.num_ops as usize || !rest.is_empty() || list.next().is_some() {
        return Err(Errno::EINVAL);
    }
    ops.iter()
        .map(|op| VaOp::read_from_bytes(op).map_err(|_| Errno::EINVAL))
        .collect()
}

fn rewrite_operation(op: VaOp, objects: &mut dyn GuestRamObjects) -> Result<Vec<VaOp>, Errno> {
    let span = op.addr..op.addr.checked_add(op.range).ok_or(Errno::EINVAL)?;
    let guest = ObjectId::new(op.handle).filter(|&id| objects.is_in_guest_ram(id));
    let Some(id) = guest.filter(|_| op.op == VA_OP_MAP) else {
        objects.unmap(span);
        return Ok(vec![op]);
    };
    let memory = |map: MemoryMap| {
        Ok(VaOp {
            handle: 0,
            op: VA_OP_MAP_MEMORY,
            offset: u64::try_from(map.start()).map_err(|_| Errno::EINVAL)?,
            addr: map.addr(),
            range: map.range(),
        })
    };
    let read_only = false;
    let executable = false;
    objects
        .map_pages(id, op.offset, op.range, op.addr, read_only, executable)?
        .into_iter()
        .map(memory)
        .collect()
}
