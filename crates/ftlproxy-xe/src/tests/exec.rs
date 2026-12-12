// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::EngineClass;
use ftlproxy_core::walk::{Completion, DriverQueueState, Name, Queue, SubmittedWork, VmRef, Walk};
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;

use super::{Recorder, Seen, walked};
use crate::Refusal;
use crate::exec::{Exec, ExecQueueCreate, engine_class};

#[test]
fn an_engine_class_of_the_uapi_is_its_class_or_unknown() {
    let video = const { narrow(DRM_XE_ENGINE_CLASS_VIDEO_DECODE) };
    let render = const { narrow(DRM_XE_ENGINE_CLASS_RENDER) };
    assert_eq!(engine_class(video), EngineClass::VideoDecode);
    assert_eq!(engine_class(render), EngineClass::Render);
    assert_eq!(engine_class(99), EngineClass::Unknown(99));
}

#[test]
fn a_queue_keeps_its_width_for_the_execs_on_it() {
    let create = DrmXeExecQueueCreate {
        width: 2,
        num_placements: 1,
        vm_id: 3,
        ..Default::default()
    };
    let new = Name::NewQueue {
        vm: VmRef::Created(3),
        unknown: Errno::ENOENT,
        state: DriverQueueState::new(2),
    };
    assert!(walked::<ExecQueueCreate>(create).contains(&Seen::Names(new)));
}

#[test]
fn an_exec_runs_as_many_batch_buffers_as_its_queue_or_none() {
    let queue = Queue {
        state: DriverQueueState::new(2),
        completion: Completion::Syncobj,
    };
    let walked = |num_batch_buffer| {
        let mut exec = DrmXeExec {
            exec_queue_id: 4,
            num_batch_buffer,
            ..Default::default()
        };
        let mut recorder = Recorder {
            queue: Some(queue),
            ..Recorder::default()
        };
        let _walked = Exec::walk(&mut exec, &mut recorder);
        recorder.seen
    };
    let denied = Seen::Denied(Some(Refusal::BatchCount));
    assert_eq!(walked(1).last(), Some(&denied));
    for batches in [0, 2] {
        let exec = SubmittedWork::Exec {
            queue: 4,
            completion: Some(Completion::Syncobj),
            writes_user_fences: Some(true),
        };
        assert!(walked(batches).contains(&Seen::Syncs(0, exec)));
    }
}

#[test]
fn an_exec_without_batch_buffers_writes_no_user_fence_in_a_long_running_vm() {
    let writes = |num_batch_buffer, completion: Option<Completion>| {
        let mut exec = DrmXeExec {
            exec_queue_id: 4,
            num_batch_buffer,
            ..Default::default()
        };
        let queue = completion.map(|completion| Queue {
            state: DriverQueueState::new(1),
            completion,
        });
        let mut recorder = Recorder {
            queue,
            ..Recorder::default()
        };
        Exec::walk(&mut exec, &mut recorder).unwrap();
        recorder.seen.into_iter().find_map(|seen| match seen {
            Seen::Syncs(
                _,
                SubmittedWork::Exec {
                    writes_user_fences, ..
                },
            ) => Some(writes_user_fences),
            _ => None,
        })
    };
    let long_running = Some(Completion::UserFence);
    assert_eq!(writes(0, long_running), Some(Some(false)));
    assert_eq!(writes(1, long_running), Some(Some(true)));
    let syncobj = Some(Completion::Syncobj);
    assert_eq!(writes(0, syncobj), Some(Some(true)), "it only signals");
    assert_eq!(writes(1, None), Some(Some(true)));
    assert_eq!(writes(0, None), Some(None), "the queue is unknown");
}

#[test]
fn an_exec_points_to_the_addresses_of_a_parallel_queue_only() {
    let exec = |num_batch_buffer| DrmXeExec {
        exec_queue_id: 4,
        num_batch_buffer,
        ..Default::default()
    };
    let parallel = walked::<Exec>(exec(2));
    assert!(parallel.contains(&Seen::Blob(16)));
    assert!(parallel.contains(&Seen::Syncs(
        0,
        SubmittedWork::Exec {
            queue: 4,
            completion: None,
            writes_user_fences: Some(true),
        }
    )));
    assert!(
        !walked::<Exec>(exec(1))
            .iter()
            .any(|seen| matches!(seen, Seen::Blob(_)))
    );
}
