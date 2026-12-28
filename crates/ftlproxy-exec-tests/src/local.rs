// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use ftlproxy_exec_local::{Exports, GroupFiles, SessionTables};
use ftlproxy_executor::{CallError, Session};
use ftlproxy_host_driver::page_size;
use ftlproxy_uapi_xe::*;
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::segment;
use ftlproxy_wire::session::{Fence, QueueId, SessionEvent, SessionVm, VmId};
use ftlproxy_wire::{Errno, SessionId};
use ftlproxy_xe::nr::EXEC;
use zerocopy::{FromBytes, IntoBytes};

use crate::fake::{FakeNode, node_file};
use crate::{no_extensions, xe_vendor};

mod busy_cycles;
mod bytes;
mod copier;
mod device_query;
mod display_timelines;
mod file_vm;
mod file_watches;
mod ids;
mod in_process;
mod objects;
mod refusals;
mod shares;
mod timelines;
mod watches;
mod wrapped;

const SIZE: u32 = 4096;

type LocalSession = ftlproxy_exec_local::LocalSession<Vendor>;

fn session() -> (Arc<FakeNode>, LocalSession) {
    let (node, session, _) = session_with_events();
    (node, session)
}

fn session_with_events() -> (Arc<FakeNode>, LocalSession, Receiver<SessionEvent>) {
    let node = Arc::new(FakeNode::without_queries());
    let (session, events) = session_on_node(&node, SessionId(1));
    (node, session, events)
}

fn session_on_node(node: &Arc<FakeNode>, id: SessionId) -> (LocalSession, Receiver<SessionEvent>) {
    session_sharing_exports(node, id, Arc::default())
}

fn session_sharing_exports(
    node: &Arc<FakeNode>,
    id: SessionId,
    exports: Arc<Exports>,
) -> (LocalSession, Receiver<SessionEvent>) {
    let (sender, events) = mpsc::channel();
    let session = LocalSession::new(
        id,
        xe_vendor(),
        node_file(node),
        Arc::new(move |event| sender.send(event).unwrap()),
        None,
        page_size(),
        SessionTables {
            exports,
            timelines: Arc::default(),
            character_files: GroupFiles::default(),
            gpu: None,
        },
    )
    .unwrap();
    (session, events)
}

fn call_bytes(
    session: &mut LocalSession,
    cmd: u32,
    args: &[u8],
    segments: &[u8],
) -> Result<Vec<u8>, Errno> {
    let executed = session
        .call(ftlproxy_uapi::ioc_nr(cmd), args, segments)
        .map_err(|error| error.errno())?;
    assert_eq!(executed.called.result?, Vec::<u8>::new());
    Ok(executed.called.args)
}

fn call<T: FromBytes + IntoBytes + zerocopy::Immutable>(
    session: &mut LocalSession,
    cmd: u32,
    args: &T,
    segments: &[u8],
) -> Result<T, Errno> {
    let returned = call_bytes(session, cmd, args.as_bytes(), segments)?;
    Ok(T::read_from_bytes(&returned).unwrap())
}

fn call_for_effect<T: IntoBytes + zerocopy::Immutable>(
    session: &mut LocalSession,
    cmd: u32,
    args: &T,
    segments: &[u8],
) -> Result<(), Errno> {
    let returned = call_bytes(session, cmd, args.as_bytes(), segments)?;
    assert_eq!(returned, args.as_bytes(), "the argument struct comes back");
    Ok(())
}

fn create(session: &mut LocalSession) -> u32 {
    let create = DrmXeGemCreate {
        size: SIZE.into(),
        placement: 1,
        cpu_caching: 1,
        ..Default::default()
    };
    call(session, DRM_IOCTL_XE_GEM_CREATE, &create, &no_extensions())
        .unwrap()
        .handle
}

fn bind(vm: u32, object: u32) -> DrmXeVmBind {
    let mut bind = DrmXeVmBind {
        vm_id: vm,
        num_binds: 1,
        ..Default::default()
    };
    let op: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut bind.anon_1);
    (op.obj, op.range, op.addr) = (object, SIZE.into(), 0x10_0000);
    bind
}

fn list(segments: &[&[u8]]) -> Vec<u8> {
    let mut list = Vec::new();
    for bytes in segments {
        segment::push(&mut list, u32::try_from(bytes.len()).unwrap())
            .unwrap()
            .copy_from_slice(bytes);
    }
    list
}

fn create_vm(session: &mut LocalSession, flags: u32) -> u32 {
    let create = DrmXeVmCreate {
        flags,
        ..Default::default()
    };
    call(session, DRM_IOCTL_XE_VM_CREATE, &create, &[])
        .unwrap()
        .vm_id
}

fn create_queue(session: &mut LocalSession, vm: u32) -> u32 {
    let create = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id: vm,
        ..Default::default()
    };
    let render = DrmXeEngineClassInstance::default();
    let segments = list(&[&[], render.as_bytes()]);
    call(session, DRM_IOCTL_XE_EXEC_QUEUE_CREATE, &create, &segments)
        .unwrap()
        .exec_queue_id
}

fn created_vm(vm: u32) -> SessionVm {
    SessionVm::Created(VmId::new(vm).unwrap())
}

fn default_bind_queue(session: &mut impl Session, vm: SessionVm) -> Result<u32, Errno> {
    let queue = session.default_bind_queue(vm);
    queue.map(QueueId::get).map_err(|error| error.errno())
}

fn create_vm_with_bind_queue(session: &mut LocalSession) -> u32 {
    let vm = create_vm(session, 0);
    let bind_queue = default_bind_queue(session, created_vm(vm));
    assert!(bind_queue.is_ok(), "{bind_queue:?}");
    vm
}

fn fence(queue: u32, point: u64) -> Fence {
    Fence {
        queue: QueueId(queue.try_into().unwrap()),
        point: point.try_into().unwrap(),
    }
}

fn exec(
    session: &mut LocalSession,
    queue: u32,
    waits: &[DrmXeSync],
) -> Result<Option<Fence>, CallError> {
    let exec = DrmXeExec {
        exec_queue_id: queue,
        num_syncs: u32::try_from(waits.len()).unwrap(),
        address: 0x10_0000,
        num_batch_buffer: 1,
        ..Default::default()
    };
    let entries = waits.as_bytes();
    let segments = if waits.is_empty() {
        Vec::new()
    } else {
        list(&[entries])
    };
    let executed = session.call(EXEC, exec.as_bytes(), &segments)?;
    let returned_segments = executed.called.result.map_err(CallError::Refused)?;
    assert_eq!(returned_segments, Vec::<u8>::new());
    let returned = DrmXeExec::read_from_bytes(&executed.called.args).unwrap();
    assert_eq!(
        (returned.syncs, returned.num_syncs),
        (0, exec.num_syncs),
        "the entries of the host stay home"
    );
    Ok(executed.fence)
}

fn destroy_queue(session: &mut LocalSession, queue: u32) -> Result<(), Errno> {
    let destroy = DrmXeExecQueueDestroy {
        exec_queue_id: queue,
        ..Default::default()
    };
    call_for_effect(session, DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, &destroy, &[])
}
