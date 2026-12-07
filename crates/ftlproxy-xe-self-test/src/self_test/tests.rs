// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::io;
use std::sync::Arc;

use ftlproxy_causes::{NextStep, causes};
use ftlproxy_executor::{CallError, Denied};
use ftlproxy_log::{LogDestination, LogIncomplete};
use ftlproxy_wire::WireError;
use ftlproxy_xe::DRIVER_NAME;

use super::*;

#[test]
fn the_self_test_serves_a_node_of_xe() {
    let picked = pick_xe(DRIVER_NAME.as_bytes());
    assert_eq!(picked.map(|vendor| vendor.drm_name()), Some(DRIVER_NAME));
}

#[test]
fn the_self_test_refuses_a_node_of_another_driver() {
    for name in [&b"i915"[..], b"amdgpu", b"XE", b"xe\0", b""] {
        let picked = pick_xe(name);
        assert!(
            picked.is_none(),
            "{:?}: {picked:?}",
            String::from_utf8_lossy(name)
        );
    }
}

#[test]
fn a_failed_step_is_the_error_of_that_step_with_the_operation_that_failed() {
    let failed = step(Step::Vm, || Err::<((), Found), _>(StepFailure::VmIdZero));

    let error = failed.expect_err("the step fails");
    assert!(
        matches!(
            error,
            SelfTestFailed::StepFailed {
                step: Step::Vm,
                source: StepFailure::VmIdZero
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_request_that_the_policy_denied_keeps_the_denial_as_its_cause() {
    let failure = StepFailure::WriteRefused(CallError::from(Denied::MustBeZero));

    let refused = failure.source().expect("the refusal is the cause");
    let denied = refused.source().expect("the denial is the cause of it");
    assert!(matches!(
        refused.downcast_ref::<CallError>(),
        Some(CallError::Denied(_))
    ));
    assert!(matches!(
        denied.downcast_ref::<Denied>(),
        Some(Denied::MustBeZero)
    ));
    assert_eq!(causes(&failure), format!("{failure}: {refused}: {denied}"));
}

#[test]
fn a_reply_that_does_not_decode_keeps_the_error_of_the_wire_as_its_cause() {
    let failure = StepFailure::ChangesMalformed(WireError::Truncated);

    let cause = failure.source().expect("the wire error is the cause");
    assert_eq!(
        cause.downcast_ref::<WireError>(),
        Some(&WireError::Truncated)
    );
}

#[test]
fn an_incomplete_log_has_the_error_of_the_write_as_its_last_cause() {
    let write_error = || io::Error::from(io::ErrorKind::StorageFull);
    let incomplete = LogIncomplete {
        destination: LogDestination::StandardError,
        source: Arc::new(write_error()),
    };
    let error = SelfTestFailed::LogIncomplete(incomplete.clone());

    assert_eq!(causes(&error), format!("{incomplete}: {}", write_error()));
    assert_eq!(error.next_step(), incomplete.next_step());
}
