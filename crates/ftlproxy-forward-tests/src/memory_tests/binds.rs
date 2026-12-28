// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU64;

use ftlproxy_core::walk::{Backing, Completion, WaitSyncs};
use ftlproxy_guest::{Submitted, Wait};
use ftlproxy_uapi_xe::*;
use ftlproxy_vm::Mapping;
use ftlproxy_wire::session::Fence;
use ftlproxy_wire::{Errno, SessionId};
use ftlproxy_xe::nr::{
    EXEC, EXEC_QUEUE_CREATE, EXEC_QUEUE_DESTROY, EXEC_QUEUE_GET_PROPERTY, VM_BIND, VM_DESTROY,
    WAIT_USER_FENCE,
};
use zerocopy::{FromBytes, IntoBytes};

use super::{
    BIND_POINT, BIND_QUEUE, CREATOR, FIRST_ID, POINT, QUEUE, Setup, bind, bind_op, created_vm, id,
    queue_id, sync,
};
use crate::tests::BASE;

#[test]
fn a_bind_crosses_with_the_id_of_its_object_and_is_recorded_in_its_vm() {
    let mut setup = Setup::new();
    let handle = setup.create(0x4000);
    let vm = setup.vm(0);
    assert_eq!(
        setup.file.vms[&created_vm(vm)].completion,
        Completion::Syncobj
    );

    let mut args = bind(vm, bind_op(handle, 0x10_0000, 0x4000), 0);
    setup.forward(VM_BIND, &mut args).unwrap();
    let sent = DrmXeVmBind::read_from_bytes(&setup.sent().args).unwrap();
    let op: DrmXeVmBindOp = zerocopy::transmute!(sent.anon_1);
    assert_eq!(op.obj, FIRST_ID);
    let returned: DrmXeVmBindOp = zerocopy::transmute!(args.anon_1);
    assert_eq!(returned.obj, handle, "the caller gets its own handle back");
    let mapping = Mapping {
        start: 0x10_0000,
        end: 0x10_4000,
        object: Some(setup.file.handles[&handle].0.clone()),
        origin: 0x10_0000,
        backing: Backing::Object { offset: 0 },
        writable: true,
    };
    assert_eq!(
        setup.file.vms[&created_vm(vm)].bindings.mappings(),
        [mapping]
    );
    assert_eq!(
        setup.file.serialized, 2,
        "the create of the VM and the bind"
    );

    let mut destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    setup.forward(VM_DESTROY, &mut destroy).unwrap();
    assert!(setup.file.vms.is_empty());
}

#[test]
fn the_operations_of_an_array_are_recorded_from_what_was_sent() {
    let mut setup = Setup::new();
    let (one, two) = (setup.create(0x1000), setup.create(0x1000));
    let vm = setup.vm(0);
    let ops = [bind_op(one, 0, 0x1000), bind_op(two, 0x1000, 0x1000)];
    setup.write_at_base(&ops);
    let mut args = DrmXeVmBind {
        vm_id: vm,
        num_binds: 2,
        ..Default::default()
    };
    args.anon_1.bindgen_union_field[0] = BASE;
    setup.forward(VM_BIND, &mut args).unwrap();
    let sent = <[DrmXeVmBindOp; 2]>::read_from_bytes(&setup.sent().segments[0]).unwrap();
    assert_eq!([sent[0].obj, sent[1].obj], [FIRST_ID, FIRST_ID + 1]);
    let objects = setup.objects(vm);
    assert_eq!(objects, [Some(id(FIRST_ID)), Some(id(FIRST_ID + 1))]);
    assert_eq!(args.anon_1.bindgen_union_field[0], BASE);
}

#[test]
fn every_operation_of_a_bind_has_room_in_the_records_of_its_vm() {
    let mut setup = Setup::new();
    let one = setup.create(0x3000);
    let vm = setup.vm(0);
    let ops = [
        bind_op(one, 0, 0x3000),
        bind_op(one, 0x1000, 0x1000),
        bind_op(one, 0x10_0000, 0x1000),
    ];
    setup.write_at_base(&ops);
    let mut args = DrmXeVmBind {
        vm_id: vm,
        num_binds: 3,
        ..Default::default()
    };
    args.anon_1.bindgen_union_field[0] = BASE;
    setup.forward(VM_BIND, &mut args).unwrap();
    let id = Some(id(FIRST_ID));
    assert_eq!(setup.objects(vm), [id, id, id, id]);
}

#[test]
fn a_bind_without_operations_only_signals() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0);
    setup.write_at_base(&signal);
    let mut args = DrmXeVmBind {
        vm_id: vm,
        num_syncs: 1,
        syncs: BASE,
        ..Default::default()
    };
    setup.forward(VM_BIND, &mut args).unwrap();
    let sent = DrmXeVmBind::read_from_bytes(&setup.sent().args).unwrap();
    assert_eq!((sent.num_binds, sent.num_syncs), (0, 0));
    assert_eq!(setup.file.signalled, [(5, None)]);
    let expected_fence = Fence {
        queue: queue_id(BIND_QUEUE),
        point: NonZeroU64::new(BIND_POINT).unwrap(),
    };
    assert_eq!(
        setup.file.signalled_with,
        Some(Submitted::Running {
            session: CREATOR,
            fence: expected_fence,
        })
    );
    assert!(
        !setup.file.proxy,
        "signal_all consumed the reserved proxy fence"
    );
    assert_eq!(setup.sent().wait, Wait::Killable);

    let calls = setup.host.sent.len();
    let wait = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 3, 0);
    let fence = sync(
        DRM_XE_SYNC_TYPE_USER_FENCE,
        DRM_XE_SYNC_FLAG_SIGNAL,
        BASE,
        1,
    );
    for refused in [wait, fence] {
        setup.write_at_base(&refused);
        let bound = setup.forward(VM_BIND, &mut args);
        assert_eq!(bound, Err(Errno::EOPNOTSUPP), "as xe refuses it");
    }
    assert_eq!(setup.host.sent.len(), calls);
}

#[test]
fn the_guest_runs_the_syncs_of_a_bind_and_the_host_gets_none() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);
    let fence_addr = BASE + 0x800;
    let syncs = [
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 3, 0),
        sync(
            DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ,
            DRM_XE_SYNC_FLAG_SIGNAL,
            5,
            9,
        ),
        sync(
            DRM_XE_SYNC_TYPE_USER_FENCE,
            DRM_XE_SYNC_FLAG_SIGNAL,
            fence_addr,
            42,
        ),
    ];
    setup.write_at_base(&syncs);
    let mut args = bind(vm, bind_op(handle, 0, 0x1000), 3);
    setup.forward(VM_BIND, &mut args).unwrap();

    let sent = DrmXeVmBind::read_from_bytes(&setup.sent().args).unwrap();
    assert_eq!((sent.num_syncs, sent.syncs), (0, 0));
    assert_eq!((args.num_syncs, args.syncs), (3, BASE));
    assert_eq!(setup.file.waited, [(3, None)]);
    assert_eq!(setup.file.signalled, [(5, Some(9))]);
    let fence = u64::read_from_bytes(&setup.memory.0[0x800..0x808]).unwrap();
    assert_eq!(fence, 42);
    assert_eq!(
        setup.host.woken, 1,
        "a write of a user fence wakes the waits for it"
    );
}

#[test]
fn a_failed_bind_signals_nothing_and_records_nothing() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);
    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0);
    setup.write_at_base(&signal);
    setup.host.failure = Some(Errno::EINVAL);
    let mut args = bind(vm, bind_op(handle, 0, 0x1000), 1);
    assert_eq!(setup.forward(VM_BIND, &mut args), Err(Errno::EINVAL));
    assert_eq!(setup.file.signalled, []);
    assert_eq!(setup.file.vms[&created_vm(vm)].bindings.mappings(), []);
}

#[test]
fn binds_that_xe_refuses_never_leave_the_guest() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let lr = setup.vm(DRM_XE_VM_CREATE_FLAG_LR_MODE);
    let calls = setup.host.sent.len();

    let mut unknown_vm = bind(lr + 1, bind_op(handle, 0, 0x1000), 0);
    assert_eq!(setup.forward(VM_BIND, &mut unknown_vm), Err(Errno::EINVAL));
    let mut unknown_object = bind(lr, bind_op(handle + 1, 0, 0x1000), 0);
    let bound = setup.forward(VM_BIND, &mut unknown_object);
    assert_eq!(bound, Err(Errno::ENOENT));

    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0);
    setup.write_at_base(&signal);
    let mut signalled = bind(lr, bind_op(handle, 0, 0x1000), 1);
    let bound = setup.forward(VM_BIND, &mut signalled);
    assert_eq!(
        bound,
        Err(Errno::EOPNOTSUPP),
        "a long-running VM signals no syncobj"
    );

    let fences = [
        sync(
            DRM_XE_SYNC_TYPE_USER_FENCE,
            DRM_XE_SYNC_FLAG_SIGNAL,
            BASE,
            1,
        ),
        sync(
            DRM_XE_SYNC_TYPE_USER_FENCE,
            DRM_XE_SYNC_FLAG_SIGNAL,
            BASE,
            2,
        ),
    ];
    setup.write_at_base(&fences);
    let mut two_fences = bind(lr, bind_op(handle, 0, 0x1000), 2);
    assert_eq!(setup.forward(VM_BIND, &mut two_fences), Err(Errno::EINVAL));
    let outside = sync(DRM_XE_SYNC_TYPE_USER_FENCE, DRM_XE_SYNC_FLAG_SIGNAL, 8, 1);
    setup.write_at_base(&outside);
    let mut faulting = bind(lr, bind_op(handle, 0, 0x1000), 1);
    assert_eq!(setup.forward(VM_BIND, &mut faulting), Err(Errno::EFAULT));
    assert_eq!(setup.host.sent.len(), calls);
}

#[test]
fn syncobj_vm_bind_forwards_host_waits_and_signals_real_proxy_fence_consumed_by_exec() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);
    let bind_queue = queue_id(BIND_QUEUE);
    assert_eq!(
        setup.file.vms[&created_vm(vm)].bind_queue,
        None,
        "the guest requests the default bind queue at the first bind on it"
    );

    // Create a user exec queue on the same VM.
    let instance = DrmXeEngineClassInstance::default();
    setup.write_at_base(&instance);
    let mut q_create = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id: vm,
        instances: BASE,
        ..Default::default()
    };
    setup.forward(EXEC_QUEUE_CREATE, &mut q_create).unwrap();
    let exec_queue = q_create.exec_queue_id;
    assert_eq!(exec_queue, QUEUE);

    // A pending fence from an earlier exec on `exec_queue` sits behind syncobj 4.
    let earlier_exec = Fence {
        queue: queue_id(exec_queue),
        point: NonZeroU64::new(2).unwrap(),
    };
    assert_eq!(setup.file.pending.insert(4, earlier_exec), None);

    // VM_BIND waits on syncobj 4 (host fence -> forwarded) and signals syncobj 5 (real proxy fence).
    let bind_syncs = [
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 4, 0),
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0),
    ];
    setup.write_at_base(&bind_syncs);
    let mut bind_args = bind(vm, bind_op(handle, 0, 0x1000), 2);
    setup.forward(VM_BIND, &mut bind_args).unwrap();
    assert_eq!(
        setup.file.vms[&created_vm(vm)].bind_queue,
        Some(bind_queue),
        "the first bind on the default bind queue requested the queue"
    );
    assert!(setup.file.bind_queues.contains(&bind_queue));
    assert!(!setup.file.queues.contains_key(&bind_queue));

    let sent_bind = DrmXeVmBind::read_from_bytes(&setup.sent().args).unwrap();
    assert_eq!((sent_bind.num_syncs, sent_bind.syncs), (1, 0));
    let forwarded_wait = DrmXeSync::read_from_bytes(&setup.sent().segments[0]).unwrap();
    let expected_wait = <ftlproxy_xe::sync::Sync as WaitSyncs>::wait_on_queue(exec_queue, 2);
    assert_eq!(forwarded_wait.as_bytes(), expected_wait.as_bytes());
    assert_eq!(
        setup.file.waited,
        [],
        "host-backed syncobj wait on VM_BIND must not block in the guest"
    );
    let bind_fence = Fence {
        queue: bind_queue,
        point: NonZeroU64::new(BIND_POINT).unwrap(),
    };
    assert_eq!(setup.file.signalled, [(5, None)]);
    assert_eq!(
        setup.file.signalled_with,
        Some(Submitted::Running {
            session: CREATOR,
            fence: bind_fence,
        })
    );

    // Subsequent XE_EXEC waits on syncobj 5 (now backed by `bind_fence`) -> forwarded straight to host.
    assert_eq!(setup.file.pending.insert(5, bind_fence), None);
    let exec_wait = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 5, 0);
    setup.write_at_base(&exec_wait);
    let mut exec_args = DrmXeExec {
        exec_queue_id: exec_queue,
        num_syncs: 1,
        syncs: BASE,
        address: 0x10_0000,
        num_batch_buffer: 1,
        ..Default::default()
    };
    setup.forward(EXEC, &mut exec_args).unwrap();

    let sent_exec = DrmXeExec::read_from_bytes(&setup.sent().args).unwrap();
    assert_eq!((sent_exec.num_syncs, sent_exec.syncs), (1, 0));
    let exec_forwarded = DrmXeSync::read_from_bytes(&setup.sent().segments[0]).unwrap();
    let expected_bind_wait =
        <ftlproxy_xe::sync::Sync as WaitSyncs>::wait_on_queue(BIND_QUEUE, BIND_POINT);
    assert_eq!(exec_forwarded.as_bytes(), expected_bind_wait.as_bytes());
    assert_eq!(setup.file.waited, []);
    assert_eq!(
        setup.file.signalled_with,
        Some(Submitted::Running {
            session: SessionId(4),
            fence: Fence {
                queue: queue_id(exec_queue),
                point: NonZeroU64::new(POINT).unwrap(),
            },
        })
    );
}

#[test]
fn syncobj_vm_bind_uses_explicit_exec_queue_or_default_bind_queue() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);

    let instance = DrmXeEngineClassInstance::default();
    setup.write_at_base(&instance);
    let mut q_create = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id: vm,
        instances: BASE,
        ..Default::default()
    };
    setup.forward(EXEC_QUEUE_CREATE, &mut q_create).unwrap();
    let explicit_queue = q_create.exec_queue_id;

    // Default bind queue (`exec_queue_id == 0`).
    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0);
    setup.write_at_base(&signal);
    let mut default_bind = bind(vm, bind_op(handle, 0, 0x1000), 1);
    setup.forward(VM_BIND, &mut default_bind).unwrap();
    assert_eq!(
        setup.file.signalled_with,
        Some(Submitted::Running {
            session: CREATOR,
            fence: Fence {
                queue: queue_id(BIND_QUEUE),
                point: NonZeroU64::new(BIND_POINT).unwrap(),
            },
        })
    );

    // Explicit bind queue (`exec_queue_id != 0`).
    setup.write_at_base(&signal);
    let mut explicit_bind = DrmXeVmBind {
        exec_queue_id: explicit_queue,
        ..bind(vm, bind_op(handle, 0x1000, 0x1000), 1)
    };
    setup.forward(VM_BIND, &mut explicit_bind).unwrap();
    assert_eq!(
        setup.file.signalled_with,
        Some(Submitted::Running {
            session: CREATOR,
            fence: Fence {
                queue: queue_id(explicit_queue),
                point: NonZeroU64::new(BIND_POINT).unwrap(),
            },
        })
    );
}

#[test]
fn lr_vm_bind_still_completes_with_submitted_done_and_guest_user_fence_write() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let lr_vm = setup.vm(DRM_XE_VM_CREATE_FLAG_LR_MODE);
    assert_eq!(setup.file.vms[&created_vm(lr_vm)].bind_queue, None);
    assert!(setup.file.queues.is_empty());

    let fence_addr = BASE + 0x800;
    let user_fence = sync(
        DRM_XE_SYNC_TYPE_USER_FENCE,
        DRM_XE_SYNC_FLAG_SIGNAL,
        fence_addr,
        99,
    );
    setup.write_at_base(&user_fence);
    let mut args = bind(lr_vm, bind_op(handle, 0, 0x1000), 1);
    setup.forward(VM_BIND, &mut args).unwrap();

    assert_eq!(setup.file.signalled_with, Some(Submitted::Done));
    assert_eq!(setup.file.waited_fences, []);
    let written = u64::read_from_bytes(&setup.memory.0[0x800..0x808]).unwrap();
    assert_eq!(written, 99);
    assert_eq!(setup.host.woken, 1);
}

#[test]
fn syncobj_vm_bind_with_user_fence_unmarshals_and_signals_before_waiting_for_fence() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);
    let fence_addr = BASE + 0x800;
    let syncs = [
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0),
        sync(
            DRM_XE_SYNC_TYPE_USER_FENCE,
            DRM_XE_SYNC_FLAG_SIGNAL,
            fence_addr,
            42,
        ),
    ];
    let expected_fence = Fence {
        queue: queue_id(BIND_QUEUE),
        point: NonZeroU64::new(BIND_POINT).unwrap(),
    };

    // If wait_fence is killed, unmarshal has already recorded the VM binding and restored caller
    // handles, and syncobj signals have already been installed, while user fence memory is NOT
    // written and wake is NOT called.
    setup.file.wait_fence_error = Some(Errno::EINTR);
    setup.write_at_base(&syncs);
    let mut args = bind(vm, bind_op(handle, 0, 0x1000), 2);
    assert_eq!(setup.forward(VM_BIND, &mut args), Err(Errno::EINTR));
    assert_eq!(setup.file.waited_fences, [expected_fence]);
    let returned: DrmXeVmBindOp = zerocopy::transmute!(args.anon_1);
    assert_eq!(returned.obj, handle);
    assert_eq!(setup.objects(vm), [Some(id(FIRST_ID))]);
    assert_eq!(setup.file.signalled, [(5, None)]);
    assert_eq!(
        setup.file.signalled_with,
        Some(Submitted::Running {
            session: CREATOR,
            fence: expected_fence,
        })
    );
    assert_eq!(
        u64::read_from_bytes(&setup.memory.0[0x800..0x808]).unwrap(),
        0,
        "user fence must not be written if wait_fence fails"
    );
    assert_eq!(setup.host.woken, 0);

    // When wait_fence succeeds on a bind, user fence memory is written and backend.wake() runs.
    setup.file.wait_fence_error = None;
    setup.write_at_base(&syncs);
    let mut next_args = bind(vm, bind_op(handle, 0x1000, 0x1000), 2);
    setup.forward(VM_BIND, &mut next_args).unwrap();
    assert_eq!(setup.file.waited_fences, [expected_fence, expected_fence]);
    assert_eq!(
        u64::read_from_bytes(&setup.memory.0[0x800..0x808]).unwrap(),
        42
    );
    assert_eq!(setup.host.woken, 1);
}

#[test]
fn synthetic_bind_queue_is_hidden_from_user_queue_ioctls() {
    let mut setup = Setup::new();
    let vm = setup.vm_after_a_default_bind();
    let bind_queue = queue_id(BIND_QUEUE);
    assert_eq!(setup.file.vms[&created_vm(vm)].bind_queue, Some(bind_queue));
    assert!(setup.file.bind_queues.contains(&bind_queue));
    assert!(!setup.file.queues.contains_key(&bind_queue));

    let calls_before = setup.host.sent.len();

    let mut get_ban = DrmXeExecQueueGetProperty {
        exec_queue_id: BIND_QUEUE,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        ..Default::default()
    };
    assert_eq!(
        setup.forward(EXEC_QUEUE_GET_PROPERTY, &mut get_ban),
        Err(Errno::ENOENT)
    );

    let mut wait = DrmXeWaitUserFence {
        addr: BASE,
        op: u16::try_from(DRM_XE_UFENCE_WAIT_OP_EQ).unwrap(),
        value: 1,
        mask: u64::MAX,
        timeout: 0,
        exec_queue_id: BIND_QUEUE,
        ..Default::default()
    };
    assert_eq!(
        setup.forward(WAIT_USER_FENCE, &mut wait),
        Err(Errno::ENOENT)
    );

    let mut exec_args = DrmXeExec {
        exec_queue_id: BIND_QUEUE,
        address: 0x10_0000,
        num_batch_buffer: 1,
        ..Default::default()
    };
    assert_eq!(setup.forward(EXEC, &mut exec_args), Err(Errno::ENOENT));
    assert_eq!(setup.host.sent.len(), calls_before);

    let mut destroy = DrmXeExecQueueDestroy {
        exec_queue_id: BIND_QUEUE,
        ..Default::default()
    };
    assert_eq!(
        setup.forward(EXEC_QUEUE_DESTROY, &mut destroy),
        Err(Errno::ENOENT)
    );
    assert_eq!(
        setup.file.idled,
        [],
        "EXEC_QUEUE_DESTROY with a synthetic bind_queue id must not idle the VM bind queue"
    );
    assert!(
        setup.file.bind_queues.contains(&bind_queue),
        "failed EXEC_QUEUE_DESTROY must leave the VM bind queue intact"
    );
}

#[test]
fn syncobj_vm_bind_caps_forwarded_host_waits_below_drm_xe_max_syncs() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);

    let pending_fence = Fence {
        queue: queue_id(QUEUE),
        point: NonZeroU64::new(POINT).unwrap(),
    };
    assert_eq!(setup.file.pending.insert(4, pending_fence), None);

    let syncs: Vec<DrmXeSync> = (1..=u64::from(DRM_XE_MAX_SYNCS))
        .map(|point| sync(DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ, 0, 4, point))
        .collect();
    setup.memory.0.resize(syncs.as_bytes().len(), 0);
    setup.write_at_base(syncs.as_slice());

    let mut args = bind(vm, bind_op(handle, 0, 0x1000), DRM_XE_MAX_SYNCS);
    setup.forward(VM_BIND, &mut args).unwrap();

    let sent = DrmXeVmBind::read_from_bytes(&setup.sent().args).unwrap();
    assert_eq!(sent.num_syncs, DRM_XE_MAX_SYNCS - 1);
    assert_eq!(
        setup.sent().segments[0].len(),
        (DRM_XE_MAX_SYNCS as usize - 1) * size_of::<DrmXeSync>()
    );
    assert_eq!(
        setup.file.waited,
        [(4, Some(u64::from(DRM_XE_MAX_SYNCS)))],
        "the 512th host wait syncobj must fall back to a guest wait"
    );
}

#[test]
fn vm_destroy_idles_and_removes_bind_queue() {
    let mut setup = Setup::new();
    let vm = setup.vm_after_a_default_bind();
    let bind_queue = queue_id(BIND_QUEUE);
    assert_eq!(setup.file.vms[&created_vm(vm)].bind_queue, Some(bind_queue));
    assert!(setup.file.bind_queues.contains(&bind_queue));
    assert!(!setup.file.queues.contains_key(&bind_queue));

    let mut destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    setup.forward(VM_DESTROY, &mut destroy).unwrap();
    assert_eq!(setup.file.idled, [bind_queue]);
    assert_eq!(setup.file.removed, [bind_queue]);
    assert!(!setup.file.bind_queues.contains(&bind_queue));
    assert!(setup.file.vms.is_empty());
}

#[test]
fn vm_destroy_without_a_bind_on_the_default_bind_queue_does_not_idle_or_remove_a_queue() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let mut destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    setup.forward(VM_DESTROY, &mut destroy).unwrap();
    assert_eq!(setup.file.idled, []);
    assert_eq!(setup.file.removed, []);
    assert!(setup.file.vms.is_empty());
}

#[test]
fn a_bind_with_an_invalid_later_sync_runs_zero_waits_and_zero_signals() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);
    let calls_before = setup.host.sent.len();
    let bad = DrmXeSync {
        reserved: [1, 0],
        ..sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 9, 0)
    };
    let syncs = [
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 3, 0),
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0),
        bad,
    ];
    setup.write_at_base(&syncs);
    let mut args = bind(vm, bind_op(handle, 0, 0x1000), 3);
    assert_eq!(setup.forward(VM_BIND, &mut args), Err(Errno::EINVAL));
    assert_eq!(setup.file.waited, []);
    assert_eq!(setup.file.signalled, []);
    assert_eq!(setup.host.sent.len(), calls_before);
}
