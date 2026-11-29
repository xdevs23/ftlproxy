// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_wire::Errno;
use zerocopy::IntoBytes;

use super::*;

fn read_ban(value: u64) -> (Result<bool, Errno>, Vec<(u32, DrmXeExecQueueGetProperty)>) {
    let mut taken = Vec::new();
    let banned = banned(7, |cmd, ban| {
        taken.push((cmd, *ban));
        ban.value = value;
        Ok(())
    });
    (banned, taken)
}

#[test]
fn the_ban_is_read_with_one_call_of_the_ban_property_of_the_queue() {
    let (_, taken) = read_ban(0);
    let asked = DrmXeExecQueueGetProperty {
        exec_queue_id: 7,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        ..Default::default()
    };
    let [(cmd, ban)] = taken[..] else {
        panic!("{} calls in place of one", taken.len());
    };
    assert_eq!(cmd, DRM_IOCTL_XE_EXEC_QUEUE_GET_PROPERTY);
    assert_eq!(ban.as_bytes(), asked.as_bytes());
}

#[test]
fn a_queue_is_banned_for_any_value_other_than_0() {
    assert_eq!(read_ban(0).0, Ok(false));
    assert_eq!(read_ban(1).0, Ok(true));
    assert_eq!(read_ban(u64::MAX).0, Ok(true));
}

#[test]
fn a_failed_read_fails_with_its_error() {
    assert_eq!(banned(7, |_, _| Err(Errno::ENOENT)), Err(Errno::ENOENT));
}
