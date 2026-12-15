// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::message::tests::reply_frame;
use crate::session;
use crate::tests::{assert_same, device, fence, object};
use crate::{
    Called, DisplayToken, Errno, HELLO_REPLY_LEN, Identity, REPLY_LEN, Reply, RequestId, SessionId,
    WireError, called_len,
};

#[test]
fn replies_survive_encoding() {
    let token = DisplayToken([3; 16]);
    let replies: [Reply<&[u8]>; 16] = [
        Reply::Identity(Identity {
            version: 1,
            device: device(),
        }),
        Reply::SessionOpened {
            session: SessionId(9),
        },
        Reply::SessionClosed,
        Reply::Called(session::Executed {
            called: Called {
                result: Ok(&[1, 0, 0, 0, 7]),
                args: &[5; 40],
            },
            fence: Some(fence(2, 9)),
            banned_queue: None,
            bind_queue: None,
        }),
        Reply::Called(session::Executed {
            called: Called {
                result: Ok(&[][..]),
                args: &[6; 40],
            },
            fence: None,
            banned_queue: None,
            bind_queue: Some(fence(2, 9).queue),
        }),
        Reply::Called(session::Executed {
            called: Called {
                result: Err(Errno::EINVAL),
                args: &[5; 40],
            },
            fence: None,
            banned_queue: None,
            bind_queue: None,
        }),
        Reply::Called(session::Executed {
            called: Called {
                result: Err(Errno::ECANCELED),
                args: &[5; 40],
            },
            fence: None,
            banned_queue: Some(fence(2, 9).queue),
            bind_queue: None,
        }),
        Reply::Mapped { offset: 1 << 33 },
        Reply::Released,
        Reply::Done,
        Reply::Held,
        Reply::Imported { object: object(12) },
        Reply::DisplayBufferExported { token, size: 65536 },
        Reply::DisplayTimelineExported { token },
        Reply::Failed(Errno::ECANCELED),
        Reply::TooShort { needed: 300 },
    ];
    for (id, reply) in replies.iter().enumerate() {
        let mut frame = reply_frame(reply, id as u64);
        let (decoded_id, decoded) = Reply::decode(&mut frame).unwrap();
        assert_eq!(decoded_id, RequestId(id as u64));
        assert_same(decoded, reply);
    }
}

#[test]
fn an_identity_without_strings_fills_the_hello_reply_length() {
    let mut device = device();
    (device.drm.name, device.drm.date, device.drm.desc) = (b"", b"", b"");
    let identity = Reply::Identity(Identity { version: 1, device });
    assert_eq!(reply_frame(&identity, 0).len(), HELLO_REPLY_LEN);
}

#[test]
fn every_session_reply_fits_the_reply_length() {
    let token = DisplayToken([4; 16]);
    let replies: [Reply<&[u8]>; 11] = [
        Reply::SessionOpened {
            session: SessionId(1),
        },
        Reply::SessionClosed,
        Reply::Mapped { offset: 0 },
        Reply::Released,
        Reply::Done,
        Reply::Held,
        Reply::Imported { object: object(1) },
        Reply::DisplayBufferExported { token, size: 4096 },
        Reply::DisplayTimelineExported { token },
        Reply::Failed(Errno::EIO),
        Reply::TooShort { needed: 1 },
    ];
    let longest = replies
        .iter()
        .map(|reply| reply_frame(reply, 0).len())
        .max();
    assert_eq!(longest, Some(REPLY_LEN));
}

#[test]
fn a_reply_is_read_for_its_own_request_only() {
    let mut frame = reply_frame(&Reply::SessionClosed, 7);
    assert_eq!(
        Reply::decode_for(&mut frame, RequestId(7)),
        Ok(Reply::SessionClosed)
    );
    assert_eq!(
        Reply::decode_for(&mut frame, RequestId(8)),
        Err(WireError::OtherRequest(RequestId(7)))
    );
}

#[test]
fn an_error_number_that_userspace_does_not_know_is_malformed() {
    let last = ftlproxy_uapi::linux::EHWPOISON;
    for (errno, decoded) in [
        (last, Ok(Reply::Failed(Errno::new(last).unwrap()))),
        (512, Err(WireError::Malformed)),
    ] {
        let mut frame = Vec::new();
        Reply::<&[u8]>::Failed(Errno::new(errno).unwrap())
            .encode(RequestId(1), &mut frame)
            .unwrap();
        assert_eq!(Reply::decode(&mut frame).map(|(_, reply)| reply), decoded);
    }
}

#[test]
fn called_len_is_the_length_of_the_frame() {
    let segments = [3, 0, 0, 0, 1, 2, 3];
    let reply: Reply<&[u8]> = Reply::Called(session::Executed {
        called: Called {
            result: Ok(&segments),
            args: &[0; 40],
        },
        fence: Some(fence(1, 1)),
        banned_queue: None,
        bind_queue: None,
    });
    assert_eq!(reply_frame(&reply, 0).len(), called_len(40, segments.len()));
}

#[test]
fn an_import_of_object_0_does_not_decode() {
    let mut frame = reply_frame(&Reply::Imported { object: object(1) }, 0);
    frame[crate::HEADER_LEN] = 0;
    assert_eq!(Reply::decode(&mut frame), Err(WireError::Malformed));
}

#[test]
fn a_display_reply_with_zero_token_does_not_decode() {
    for reply in [
        Reply::<&[u8]>::DisplayBufferExported {
            token: DisplayToken::ZERO,
            size: 4096,
        },
        Reply::DisplayTimelineExported {
            token: DisplayToken::ZERO,
        },
    ] {
        let mut frame = reply_frame(&reply, 0);
        assert_eq!(Reply::decode(&mut frame), Err(WireError::Malformed));
    }
}
