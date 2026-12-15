// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::session;
use crate::tests::{assert_same, fence, object, timeline};
use crate::{Called, Errno, HEADER_LEN, RequestId, WireError};

#[test]
fn session_replies_and_events_survive_encoding() {
    let fence = fence(3, 9);
    let messages: [session::FromHost<&[u8]>; 16] = [
        session::FromHost::Reply(
            RequestId(7),
            Ok(session::SessionReply::Executed(session::Executed {
                called: Called {
                    result: Ok(&[1, 0, 0, 0, 7]),
                    args: &[5; 16],
                },
                fence: Some(fence),
                banned_queue: None,
                bind_queue: None,
            })),
        ),
        session::FromHost::Reply(
            RequestId(7),
            Ok(session::SessionReply::Executed(session::Executed {
                called: Called {
                    result: Ok(&[][..]),
                    args: &[6; 16],
                },
                fence: None,
                banned_queue: None,
                bind_queue: Some(fence.queue),
            })),
        ),
        session::FromHost::Reply(
            RequestId(7),
            Ok(session::SessionReply::Executed(session::Executed {
                called: Called {
                    result: Err(Errno::EINVAL),
                    args: &[5; 16],
                },
                fence: None,
                banned_queue: None,
                bind_queue: None,
            })),
        ),
        session::FromHost::Reply(
            RequestId(7),
            Ok(session::SessionReply::Executed(session::Executed {
                called: Called {
                    result: Err(Errno::ECANCELED),
                    args: &[5; 16],
                },
                fence: None,
                banned_queue: Some(fence.queue),
                bind_queue: None,
            })),
        ),
        session::FromHost::Reply(RequestId(7), Ok(session::SessionReply::Bytes(&[3; 5]))),
        session::FromHost::Reply(RequestId(7), Ok(session::SessionReply::Changes(&[]))),
        session::FromHost::Reply(RequestId(7), Ok(session::SessionReply::Done)),
        session::FromHost::Reply(
            RequestId(7),
            Ok(session::SessionReply::Exported(session::ExportId(9))),
        ),
        session::FromHost::Reply(
            RequestId(7),
            Ok(session::SessionReply::Imported(object(u32::MAX))),
        ),
        session::FromHost::Reply(
            RequestId(7),
            Ok(session::SessionReply::TimelineExported(timeline(5))),
        ),
        session::FromHost::Reply(RequestId(7), Err(Errno::ENODEV)),
        session::FromHost::Event(session::SessionEvent::FenceSignalled(fence)),
        session::FromHost::Event(session::SessionEvent::WatchFired {
            watch: session::WatchId(4),
            result: Err(Errno::EIO),
        }),
        session::FromHost::Event(session::SessionEvent::Lost(Errno::EIO)),
        session::FromHost::Event(session::SessionEvent::TimelineSignalled {
            timeline: timeline(5),
            point: 77,
        }),
        session::FromHost::Event(session::SessionEvent::QueueBanned(fence.queue)),
    ];
    for message in messages {
        let mut frame = Vec::new();
        message.encode(&mut frame).unwrap();
        assert_same(session::FromHost::decode(&mut frame).unwrap(), message);
    }
}

#[test]
fn a_reply_without_a_point_names_no_queue() {
    let mut frame = Vec::new();
    session::FromHost::Reply(
        RequestId(2),
        Ok(session::SessionReply::Executed(session::Executed {
            called: Called {
                result: Ok(&[][..]),
                args: &[0; 8],
            },
            fence: Some(fence(3, 1)),
            banned_queue: None,
            bind_queue: None,
        })),
    )
    .encode(&mut frame)
    .unwrap();
    let point = HEADER_LEN + 16;
    frame[point..point + 8].fill(0);
    assert_eq!(
        session::FromHost::decode(&mut frame),
        Err(WireError::Malformed)
    );
}

#[test]
fn an_executed_reply_with_nonzero_reserved_does_not_decode() {
    let mut frame = Vec::new();
    session::FromHost::Reply(
        RequestId(2),
        Ok(session::SessionReply::Executed(session::Executed {
            called: Called {
                result: Ok(&[][..]),
                args: &[0; 8],
            },
            fence: None,
            banned_queue: None,
            bind_queue: Some(fence(4, 1).queue),
        })),
    )
    .encode(&mut frame)
    .unwrap();
    let reserved = HEADER_LEN + 28;
    frame[reserved] = 1;
    assert_eq!(
        session::FromHost::decode(&mut frame),
        Err(WireError::Malformed)
    );
}

#[test]
fn a_session_event_has_no_request() {
    let mut frame = Vec::new();
    session::FromHost::<&[u8]>::Event(session::SessionEvent::FenceSignalled(fence(1, 1)))
        .encode(&mut frame)
        .unwrap();
    frame[8] = 1;
    assert_eq!(
        session::FromHost::decode(&mut frame),
        Err(WireError::Malformed)
    );
}

#[test]
fn a_session_queue_banned_event_names_a_queue() {
    let mut frame = Vec::new();
    session::FromHost::<&[u8]>::Event(session::SessionEvent::QueueBanned(fence(3, 1).queue))
        .encode(&mut frame)
        .unwrap();
    frame[HEADER_LEN..HEADER_LEN + 4].fill(0);
    assert_eq!(
        session::FromHost::decode(&mut frame),
        Err(WireError::Malformed)
    );
}
