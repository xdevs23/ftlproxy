// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_backend_objects::Failure;
use ftlproxy_executor::Denied;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_xe::nr::{EXEC_QUEUE_CREATE, GEM_CREATE, VM_CREATE};
use zerocopy::IntoBytes;

use super::setup::Setup;
use crate::no_extensions;

#[test]
fn backend_only_calls_still_enforce_the_host_policy() {
    let mut setup = Setup::new();
    let create = DrmXeGemCreate {
        size: 0,
        placement: 1,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
        ..Default::default()
    };
    let failed = setup.call(GEM_CREATE, &create, &no_extensions(), Some(&[]));
    assert_eq!(failed.err().map(|error| error.errno()), Some(Errno::EINVAL));
    assert_eq!(setup.seen(), []);
}

#[test]
fn a_use_that_the_policy_denies_fails_with_the_reason() {
    let mut setup = Setup::new();
    let fault = DrmXeVmCreate {
        flags: DRM_XE_VM_CREATE_FLAG_LR_MODE | DRM_XE_VM_CREATE_FLAG_FAULT_MODE,
        ..Default::default()
    };
    let failed = setup.call(VM_CREATE, &fault, &[], None);
    let Err(Failure::Denied {
        nr: VM_CREATE,
        selector: None,
        denied: denied @ Denied::Use(_),
    }) = failed
    else {
        panic!("{failed:?}");
    };
    assert_eq!(denied.to_string(), "the use VmCreateFlag(4) is not allowed");
    assert_eq!(setup.seen(), []);
}

#[test]
fn creating_a_queue_for_an_unknown_vm_fails_with_the_error_of_the_walk() {
    let mut setup = Setup::new();
    let create = DrmXeExecQueueCreate {
        width: 1,
        num_placements: 1,
        vm_id: 99,
        ..Default::default()
    };
    let mut segments = no_extensions();
    ftlproxy_wire::segment::append(
        &mut segments,
        DrmXeEngineClassInstance::default().as_bytes(),
    )
    .unwrap();
    let failed = setup.call(EXEC_QUEUE_CREATE, &create, &segments, None);
    assert!(
        matches!(
            failed,
            Err(Failure::Refused {
                nr: EXEC_QUEUE_CREATE,
                errno: Errno::ENOENT,
                ..
            })
        ),
        "{failed:?}"
    );
    assert_eq!(setup.seen(), []);
}
