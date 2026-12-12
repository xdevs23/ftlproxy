// SPDX-License-Identifier: GPL-3.0-only

use std::ops::Range as Span;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use ftlproxy_core::driver::Condition;
use ftlproxy_core::walk::{Signal, Syncs};
use ftlproxy_host_driver::bind::{
    BindCompletion, BindError, MemoryBindError, MemoryBinder, MemoryMap,
};
use ftlproxy_host_driver::{Node, UserFenceWait, WaitEnd, call};
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_VM_BIND, DRM_XE_DEVICE_QUERY_GT_LIST, DRM_XE_VM_BIND_FLAG_READONLY,
    DRM_XE_VM_BIND_OP_MAP, DRM_XE_VM_BIND_OP_MAP_USERPTR, DRM_XE_VM_BIND_OP_UNMAP, DrmXeVmBind,
    DrmXeVmBindOp,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Compare, SessionVm};
use ftlproxy_xe::sync::Sync;
use zerocopy::{Immutable, IntoBytes, KnownLayout};

use crate::query::{coherent_pat, device_query};
use crate::wait::Waiting;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BindReturn {
    Waited,
    Ordered,
}

pub(crate) struct ObjectMap {
    pub(crate) handle: u32,
    pub(crate) offset: u64,
    pub(crate) addr: u64,
    pub(crate) range: u64,
    pub(crate) pat_index: u16,
}

#[derive(Clone, Copy, IntoBytes, Immutable, KnownLayout)]
#[repr(transparent)]
pub(crate) struct ObjectOp(DrmXeVmBindOp);

impl ObjectOp {
    #[must_use]
    pub(crate) fn map(map: &ObjectMap) -> ObjectOp {
        let mut op = DrmXeVmBindOp {
            obj: map.handle,
            pat_index: map.pat_index,
            range: map.range,
            addr: map.addr,
            op: DRM_XE_VM_BIND_OP_MAP,
            ..Default::default()
        };
        op.anon_1.bindgen_union_field = [map.offset];
        ObjectOp(op)
    }

    #[must_use]
    pub(crate) fn unmap(span: &Span<u64>) -> ObjectOp {
        ObjectOp(DrmXeVmBindOp {
            range: span.end - span.start,
            addr: span.start,
            op: DRM_XE_VM_BIND_OP_UNMAP,
            ..Default::default()
        })
    }
}

#[derive(Clone, Copy, IntoBytes, Immutable, KnownLayout)]
#[repr(transparent)]
pub(crate) struct BindOp(DrmXeVmBindOp);

impl BindOp {
    #[must_use]
    pub(crate) fn map_memory(map: &MemoryMap, pat_index: u16) -> BindOp {
        let mut op = DrmXeVmBindOp {
            pat_index,
            range: map.range(),
            addr: map.addr(),
            op: DRM_XE_VM_BIND_OP_MAP_USERPTR,
            flags: if map.read_only() {
                DRM_XE_VM_BIND_FLAG_READONLY
            } else {
                0
            },
            ..Default::default()
        };
        op.anon_1.bindgen_union_field = [map.start() as u64];
        BindOp(op)
    }
}

impl From<ObjectOp> for BindOp {
    fn from(op: ObjectOp) -> BindOp {
        BindOp(op.0)
    }
}

/// The id of the VM `vm`: xe files have only the VMs that `VM_CREATE` makes, so a bind into an
/// implicit VM of the file is refused as a bind into a VM that the file lacks.
pub(crate) fn created_vm(vm: SessionVm) -> Result<u32, BindError> {
    match vm {
        SessionVm::Created(id) => Ok(id.get()),
        SessionVm::OfFile => Err(BindError::Refused(Errno::EINVAL)),
    }
}

pub(crate) fn bind_objects(
    node: &dyn Node,
    vm: u32,
    ops: &[ObjectOp],
    returns: BindReturn,
) -> Result<(), BindError> {
    // SAFETY: no operation maps memory of this process, which the type of the operations ensures.
    unsafe { issue_bind(node, vm, zerocopy::transmute_ref!(ops), returns) }
}

pub(crate) fn bind(
    node: &dyn Node,
    vm: u32,
    ops: &[BindOp],
    returns: BindReturn,
) -> Result<(), BindError> {
    // SAFETY: the memory of this process that an operation maps remains mapped for as long as the
    // VM maps it, which the type of the operations ensures.
    unsafe { issue_bind(node, vm, zerocopy::transmute_ref!(ops), returns) }
}

/// # Safety
///
/// The memory of this process that an operation of `ops` maps must remain mapped, readable and,
/// unless the operation is read-only, writable, for as long as the VM maps the range of the
/// operation, so that the GPU accesses no other memory through that range.
unsafe fn issue_bind(
    node: &dyn Node,
    vm: u32,
    ops: &[DrmXeVmBindOp],
    returns: BindReturn,
) -> Result<(), BindError> {
    let num_binds = u32::try_from(ops.len()).map_err(|_| BindError::TooManyOperations)?;
    let mut bind = DrmXeVmBind {
        vm_id: vm,
        num_binds,
        ..Default::default()
    };
    match ops {
        [op] => {
            let inline: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut bind.anon_1);
            *inline = *op;
        }
        _ => bind.anon_1.bindgen_union_field[0] = ops.as_ptr().addr() as u64,
    }
    let fence = BindFence::new(None);
    let signal = Sync::signal(fence.signal());
    if returns == BindReturn::Waited {
        (bind.num_syncs, bind.syncs) = (1, (&raw const signal).addr() as u64);
    }
    // SAFETY: the ioctl is the only way to map memory into a VM, and the struct is the one of the
    // command. It has no extension, and points to its operations and to its sync entry, which
    // remain valid until the ioctl returns. The user fence remains valid until the kernel wrote
    // it, as `BindFence::complete` waits for that or leaks the fence. The caller vouches for the
    // memory of the operations.
    unsafe { call(node, DRM_IOCTL_XE_VM_BIND, &mut bind) }.map_err(BindError::Refused)?;
    match returns {
        BindReturn::Waited => fence.complete(node).map_err(BindError::Unfinished),
        BindReturn::Ordered => Ok(()),
    }
}

pub(crate) struct BindFence {
    fence: Box<AtomicU64>,
    queue: Option<u32>,
}

impl BindFence {
    pub(crate) fn new(queue: Option<u32>) -> BindFence {
        BindFence {
            fence: Box::new(AtomicU64::new(0)),
            queue,
        }
    }

    fn leave_to_kernel(self) {
        std::mem::forget(self.fence);
    }

    fn complete(self, node: &dyn Node) -> Result<(), Errno> {
        let written = Condition {
            value: 1,
            mask: u64::MAX,
            compare: Compare::Equal,
        };
        let addr = self.fence.as_ptr().addr() as u64;
        let mut wait = Waiting::new(addr, written, self.queue);
        let mut queue_ended = None;
        loop {
            wait.arm();
            // SAFETY: the address is the fence, which lives until the kernel wrote it.
            match unsafe { wait.wait(node) } {
                WaitEnd::Met => return queue_ended.map_or(Ok(()), Err),
                WaitEnd::Woken | WaitEnd::Disarmed => {}
                WaitEnd::QueueEnded(errno) => {
                    queue_ended = Some(errno);
                    wait = Waiting::new(addr, written, None);
                }
                WaitEnd::Failed(errno) => {
                    self.leave_to_kernel();
                    return Err(queue_ended.unwrap_or(errno));
                }
            }
        }
    }
}

impl BindCompletion for BindFence {
    fn signal(&self) -> Signal {
        Signal::UserFence {
            addr: self.fence.as_ptr().addr() as u64,
            value: 1,
        }
    }

    fn wait(self: Box<Self>, node: &dyn Node) -> Result<(), Errno> {
        self.complete(node)
    }
}

pub(crate) struct UserptrBinder {
    node: Arc<dyn Node>,
    pat_index: Option<u16>,
}

impl UserptrBinder {
    pub(crate) fn new(node: &Arc<dyn Node>) -> UserptrBinder {
        UserptrBinder {
            node: node.clone(),
            pat_index: None,
        }
    }

    fn pat_index(&mut self) -> Result<u16, MemoryBindError> {
        if let Some(pat_index) = self.pat_index {
            return Ok(pat_index);
        }
        let gts = device_query(&*self.node, DRM_XE_DEVICE_QUERY_GT_LIST)
            .map_err(MemoryBindError::DeviceQuery)?;
        let pat_index = coherent_pat(&gts).map_err(MemoryBindError::UnknownDevice)?;
        self.pat_index = Some(pat_index);
        Ok(pat_index)
    }
}

impl MemoryBinder for UserptrBinder {
    fn bind(&mut self, vm: SessionVm, maps: &[MemoryMap]) -> Result<(), MemoryBindError> {
        let vm = created_vm(vm).map_err(MemoryBindError::Bind)?;
        let pat_index = self.pat_index()?;
        let ops: Vec<_> = (maps.iter())
            .map(|map| BindOp::map_memory(map, pat_index))
            .collect();
        bind(&*self.node, vm, &ops, BindReturn::Waited).map_err(|error| match error {
            BindError::Refused(errno) if errno == Errno::EFAULT => MemoryBindError::Unreachable,
            error => MemoryBindError::Bind(error),
        })
    }

    fn unbind(&mut self, vm: SessionVm, spans: &[Span<u64>]) -> Result<(), BindError> {
        let ops: Vec<_> = spans.iter().map(ObjectOp::unmap).collect();
        bind_objects(&*self.node, created_vm(vm)?, &ops, BindReturn::Waited)
    }
}
