// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::walk::Completion;
use ftlproxy_file_vm_stand_in::uapi::{IOCTL_MESSAGE, MESSAGE_REVERSE, Message};
use ftlproxy_wire::Errno;
use zerocopy::IntoBytes;

use super::FileVmSetup;

#[test]
fn a_caller_sized_call_sends_the_payload_and_returns_the_argument_bytes_that_the_host_returned() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let message = Message {
        kind: MESSAGE_REVERSE,
        pad: 0,
    };
    let sent = [message.as_bytes(), b"payload"].concat();
    let reversed = [message.as_bytes(), b"daolyap"].concat();

    let mut args = sent.clone();
    setup.forward(IOCTL_MESSAGE, &mut args[..]).unwrap();
    assert_eq!(setup.host.sent.last().unwrap().args, sent);
    assert_eq!(args, reversed);

    let mut failed = sent.clone();
    setup.host.fail_next = Some(Errno::EINVAL);
    assert_eq!(
        setup.forward(IOCTL_MESSAGE, &mut failed[..]),
        Err(Errno::EINVAL)
    );
    assert_eq!(
        failed, reversed,
        "a failed call returns the argument bytes that the host returned"
    );

    let mut short_reply_args = sent.clone();
    setup.host.short_reply = true;
    assert_eq!(
        setup.forward(IOCTL_MESSAGE, &mut short_reply_args[..]),
        Err(Errno::EIO)
    );
    assert_eq!(
        short_reply_args, sent,
        "a reply with a length other than the length of the call leaves the argument bytes unchanged"
    );
}

#[test]
fn a_caller_sized_call_shorter_than_the_struct_fails_with_einval_in_the_guest() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let message = Message {
        kind: MESSAGE_REVERSE,
        pad: 0,
    };
    let mut short = message.as_bytes()[..size_of::<Message>() - 1].to_vec();

    assert_eq!(
        setup.forward(IOCTL_MESSAGE, &mut short[..]),
        Err(Errno::EINVAL)
    );
    assert!(setup.host.sent.is_empty());
}

#[test]
fn a_message_of_an_unknown_kind_fails_with_einval_in_the_guest() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let message = Message {
        kind: MESSAGE_REVERSE + 1,
        pad: 0,
    };
    let mut args = [message.as_bytes(), b"payload"].concat();

    assert_eq!(
        setup.forward(IOCTL_MESSAGE, &mut args[..]),
        Err(Errno::EINVAL)
    );
    assert!(setup.host.sent.is_empty());
}
