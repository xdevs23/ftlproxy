// SPDX-License-Identifier: GPL-3.0-only

use std::sync::atomic::Ordering;

use ftlproxy_uapi_xe::*;
use ftlproxy_xe::testing::EXEC;

use super::recording_session::RecordedRequest;
use super::setup::{Setup, run};
use super::{PAGE, RAM};

#[test]
fn an_exec_and_its_completion_have_no_copy_round_trip() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM, 1)]);
    let vm = setup.vm();
    setup.bind(vm, DRM_XE_VM_BIND_OP_MAP, object, 0x4000, PAGE);
    let queue = setup.queue(vm);
    setup.forget_seen();
    setup.walks.store(0, Ordering::Relaxed);
    let fence = setup.exec(queue);
    assert_eq!(setup.seen(), [RecordedRequest::Call(EXEC)]);
    assert_eq!(setup.walks.load(Ordering::Relaxed), 1, "no output walk");
    let memory = setup.memory.clone();
    let reported = setup
        .objects
        .reported(
            setup.executor.as_mut(),
            &memory,
            vec![ftlproxy_wire::session::SessionEvent::FenceSignalled(fence)],
        )
        .unwrap();
    assert_eq!(reported.len(), 1);
    assert_eq!(setup.seen(), []);
}
