// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU64;

use ftlproxy_core::walk::{Completion, DriverQueueState, Queue};
use ftlproxy_guest::{Submitted, Wait};
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::session::Fence;
use ftlproxy_wire::{Errno, SessionId};
use ftlproxy_xe::nr::{EXEC, EXEC_QUEUE_CREATE, EXEC_QUEUE_DESTROY, EXEC_QUEUE_GET_PROPERTY};
use zerocopy::{FromBytes, IntoBytes};

use super::{POINT, QUEUE, Setup, queue_id, sync};
use crate::tests::BASE;

impl Setup {
    fn queue(&mut self, vm: u32, width: u16) -> u32 {
        let instance = DrmXeEngineClassInstance::default();
        let instances: Vec<_> = (0..width).map(|_| instance).collect();
        self.write_at_base(instances.as_slice());
        let mut create = DrmXeExecQueueCreate {
            width,
            num_placements: 1,
            vm_id: vm,
            instances: BASE,
            ..Default::default()
        };
        self.forward(EXEC_QUEUE_CREATE, &mut create).unwrap();
        create.exec_queue_id
    }

    fn exec(&mut self, queue: u32, batches: u16, syncs: &[DrmXeSync]) -> Result<(), Errno> {
        self.write_at_base(syncs);
        let mut exec = DrmXeExec {
            exec_queue_id: queue,
            num_syncs: u32::try_from(syncs.len()).unwrap(),
            syncs: BASE,
            address: 0x10_0000,
            num_batch_buffer: batches,
            ..Default::default()
        };
        self.forward(EXEC, &mut exec)?;
        assert_eq!(
            (exec.num_syncs, exec.syncs),
            (u32::try_from(syncs.len()).unwrap(), BASE)
        );
        Ok(())
    }
}

#[test]
fn a_queue_crosses_by_the_id_of_the_host_and_runs_as_its_vm_runs() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let queue = setup.queue(vm, 2);
    assert_eq!(queue, QUEUE);
    assert_eq!(setup.sent().wait, Wait::Killable);
    let created = Queue {
        state: DriverQueueState::new(2),
        completion: Completion::Syncobj,
    };
    assert_eq!(setup.file.queues[&queue_id(QUEUE)], created);

    let mut destroy = DrmXeExecQueueDestroy {
        exec_queue_id: queue,
        ..Default::default()
    };
    setup.forward(EXEC_QUEUE_DESTROY, &mut destroy).unwrap();
    assert!(!setup.file.queues.contains_key(&queue_id(QUEUE)));
    assert_eq!(setup.file.idled, [queue_id(QUEUE)], "the work went first");
    assert_eq!(setup.file.removed, [queue_id(QUEUE)]);
}

#[test]
fn an_exec_hands_the_host_its_user_fence_and_its_waits_for_the_work_of_the_session() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let queue = setup.queue(vm, 1);
    let earlier = Fence {
        queue: queue_id(QUEUE),
        point: NonZeroU64::new(2).unwrap(),
    };
    assert_eq!(setup.file.pending.insert(4, earlier), None);
    let user_fence = sync(
        DRM_XE_SYNC_TYPE_USER_FENCE,
        DRM_XE_SYNC_FLAG_SIGNAL,
        0x20_0000,
        1,
    );
    let syncs = [
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 3, 0),
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 4, 0),
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0),
        user_fence,
    ];
    setup.exec(queue, 1, &syncs).unwrap();

    let sent = setup.sent();
    assert_eq!(sent.wait, Wait::Killable);
    let args = DrmXeExec::read_from_bytes(&sent.args).unwrap();
    assert_eq!((args.num_syncs, args.syncs), (2, 0));
    let host = <[DrmXeSync; 2]>::read_from_bytes(&sent.segments[0]).unwrap();
    let wait = <ftlproxy_xe::sync::Sync as ftlproxy_core::walk::WaitSyncs>::wait_on_queue(QUEUE, 2);
    assert_eq!(host.as_bytes(), [wait, user_fence].as_bytes());
    assert_eq!(
        setup.file.waited,
        [(3, None)],
        "the guest waits for the rest"
    );
    assert_eq!(setup.file.signalled, [(5, None)]);
    let point = Fence {
        queue: queue_id(QUEUE),
        point: NonZeroU64::new(POINT).unwrap(),
    };
    let running = Submitted::Running {
        session: SessionId(4),
        fence: point,
    };
    assert_eq!(setup.file.signalled_with, Some(running));
    assert_eq!(
        setup.host.woken, 0,
        "the GPU writes the user fence of an exec"
    );
}

#[test]
fn an_exec_without_syncs_sends_none() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let queue = setup.queue(vm, 1);
    setup.exec(queue, 1, &[]).unwrap();
    let args = DrmXeExec::read_from_bytes(&setup.sent().args).unwrap();
    assert_eq!((args.num_syncs, args.syncs), (0, 0));
    assert_eq!(setup.sent().segments, Vec::<Vec<u8>>::new());
    assert!(!setup.file.proxy, "nothing takes the fence of its work");
}

#[test]
fn execs_that_xe_refuses_never_leave_the_guest() {
    let mut setup = Setup::new();
    let lr = setup.vm(DRM_XE_VM_CREATE_FLAG_LR_MODE);
    let queue = setup.queue(lr, 2);
    let calls = setup.host.sent.len();
    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0);
    assert_eq!(setup.exec(queue + 1, 2, &[]), Err(Errno::ENOENT));
    assert_eq!(setup.exec(0, 2, &[]), Err(Errno::ENOENT));
    assert_eq!(setup.exec(queue, 1, &[]), Err(Errno::EINVAL));
    assert_eq!(
        setup.exec(queue, 2, &[signal]),
        Err(Errno::EOPNOTSUPP),
        "a long-running VM signals no syncobj"
    );
    assert_eq!(setup.host.sent.len(), calls);
    assert_eq!(setup.file.signalled, []);
    setup.exec(queue, 0, &[]).unwrap();
}

#[test]
fn an_exec_that_signals_without_a_point_fails() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let queue = setup.queue(vm, 1);
    setup.host.pointless = true;
    let signal = sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0);
    assert_eq!(setup.exec(queue, 1, &[signal]), Err(Errno::EIO));
    assert_eq!(setup.file.signalled, []);
    setup.exec(queue, 1, &[]).unwrap();
}

#[test]
fn exec_queue_get_property_ban_is_served_locally_without_backend_rpc() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let queue = setup.queue(vm, 1);
    let calls = setup.host.sent.len();

    let mut args = DrmXeExecQueueGetProperty {
        exec_queue_id: queue,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        value: 7,
        ..Default::default()
    };
    setup.forward(EXEC_QUEUE_GET_PROPERTY, &mut args).unwrap();
    assert_eq!(args.value, 0);

    assert!(setup.file.banned_queues.insert(queue_id(queue)));
    setup.forward(EXEC_QUEUE_GET_PROPERTY, &mut args).unwrap();
    assert_eq!(args.value, 1);

    for unknown in [0, queue + 1] {
        for property in [
            DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
            DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN + 1,
        ] {
            let mut missing = DrmXeExecQueueGetProperty {
                exec_queue_id: unknown,
                property,
                ..Default::default()
            };
            assert_eq!(
                setup.forward(EXEC_QUEUE_GET_PROPERTY, &mut missing),
                Err(Errno::ENOENT)
            );
        }
    }

    for mut invalid in [
        DrmXeExecQueueGetProperty {
            exec_queue_id: queue,
            property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN + 1,
            ..Default::default()
        },
        DrmXeExecQueueGetProperty {
            extensions: 1,
            exec_queue_id: queue,
            property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
            ..Default::default()
        },
        DrmXeExecQueueGetProperty {
            exec_queue_id: queue,
            property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
            reserved: [1, 0],
            ..Default::default()
        },
        DrmXeExecQueueGetProperty {
            exec_queue_id: queue,
            property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
            reserved: [0, 1],
            ..Default::default()
        },
    ] {
        assert_eq!(
            setup.forward(EXEC_QUEUE_GET_PROPERTY, &mut invalid),
            Err(Errno::EINVAL)
        );
    }

    assert_eq!(
        setup.host.sent.len(),
        calls,
        "EXEC_QUEUE_GET_PROPERTY must never send a backend RPC"
    );
}

#[test]
fn failed_exec_with_banned_queue_marks_queue_banned_synchronously() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let queue = setup.queue(vm, 1);

    let mut args = DrmXeExecQueueGetProperty {
        exec_queue_id: queue,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        ..Default::default()
    };
    setup.forward(EXEC_QUEUE_GET_PROPERTY, &mut args).unwrap();
    assert_eq!(args.value, 0);

    setup.host.failure = Some(Errno::ECANCELED);
    setup.host.failing = Some(EXEC);
    setup.host.banned_queue = Some(queue_id(queue));
    assert_eq!(setup.exec(queue, 1, &[]), Err(Errno::ECANCELED));

    let calls = setup.host.sent.len();
    setup.forward(EXEC_QUEUE_GET_PROPERTY, &mut args).unwrap();
    assert_eq!(args.value, 1);
    assert_eq!(
        setup.host.sent.len(),
        calls,
        "EXEC_QUEUE_GET_PROPERTY must observe synchronous ban with zero extra RPCs"
    );
}

#[test]
fn exec_reserves_host_sync_room_for_user_fence_signals_alongside_waits() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let queue = setup.queue(vm, 1);

    let pending_fence = Fence {
        queue: queue_id(queue),
        point: NonZeroU64::new(POINT).unwrap(),
    };
    assert_eq!(setup.file.pending.insert(4, pending_fence), None);

    let max = usize::try_from(DRM_XE_MAX_SYNCS).unwrap();
    let mut syncs = Vec::with_capacity(max);
    for point in 1..u64::from(DRM_XE_MAX_SYNCS) {
        syncs.push(sync(DRM_XE_SYNC_TYPE_TIMELINE_SYNCOBJ, 0, 4, point));
    }
    syncs.push(sync(
        DRM_XE_SYNC_TYPE_USER_FENCE,
        DRM_XE_SYNC_FLAG_SIGNAL,
        0x20_0000,
        0x55,
    ));
    setup.memory.0.resize(syncs.as_bytes().len(), 0);

    setup.exec(queue, 1, &syncs).unwrap();

    let sent_exec = setup.host.sent.last().unwrap();
    let args = DrmXeExec::read_from_bytes(&sent_exec.args).unwrap();
    assert_eq!(
        args.num_syncs,
        DRM_XE_MAX_SYNCS - 1,
        "host must receive at most DRM_XE_MAX_SYNCS - 1 syncs including user-fence sends"
    );
    assert_eq!(
        setup.file.waited.len(),
        1,
        "one host-fence wait must fall back to local wait so user-fence + host signal fit"
    );
}

#[test]
fn an_exec_with_an_invalid_later_sync_runs_zero_waits_and_zero_signals() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let queue = setup.queue(vm, 1);
    let calls_before = setup.host.sent.len();
    let bad = DrmXeSync {
        reserved: [0, 1],
        ..sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 9, 0)
    };
    let syncs = [
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, 0, 3, 0),
        sync(DRM_XE_SYNC_TYPE_SYNCOBJ, DRM_XE_SYNC_FLAG_SIGNAL, 5, 0),
        bad,
    ];
    assert_eq!(setup.exec(queue, 1, &syncs), Err(Errno::EINVAL));
    assert_eq!(setup.file.waited, []);
    assert_eq!(setup.file.signalled, []);
    assert_eq!(setup.host.sent.len(), calls_before);
}
