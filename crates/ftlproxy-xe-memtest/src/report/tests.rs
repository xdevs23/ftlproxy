// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_wire::Errno;
use serde_json::{Value, json};

use super::*;

fn shown(step: StepKind, error: MemtestError) -> Value {
    serde_json::to_value(failed(step)(error)).unwrap()
}

#[test]
fn a_banned_queue_fails_the_ban_step_as_a_finding_without_an_error_number() {
    let banned = shown(StepKind::QueueBan, MemtestError::QueueBanned { queue: 3 });
    assert_eq!(banned["step"], json!("queue_ban"));
    assert_eq!(banned["cause"], json!("found"));
    assert_eq!(banned.get("result"), None);
}

#[test]
fn a_failed_ioctl_fails_its_step_as_a_call_with_its_error_number() {
    let errno = Errno::EIO;
    let failed = shown(StepKind::Exec, MemtestError::Ioctl { cmd: 1, errno });
    assert_eq!(failed["step"], json!("exec"));
    assert_eq!(failed["cause"], json!("call"));
    assert_eq!(failed["result"], json!(libc::EIO));
}
