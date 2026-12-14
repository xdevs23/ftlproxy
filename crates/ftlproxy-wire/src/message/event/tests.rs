// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::message::tests::session_object;
use crate::session;
use crate::tests::fence;
use crate::{DisplayToken, EVENT_LEN, Errno, Event, HEADER_LEN, Loss, SessionId, WireError};

#[test]
fn events_survive_encoding_within_the_event_length() {
    for event in [
        Event::Lost(Loss::Session {
            session: SessionId(2),
            reason: Errno::ECANCELED,
        }),
        Event::Lost(Loss::Device),
        Event::Release(session_object(2, 8)),
        Event::FenceSignalled {
            session: SessionId(2),
            fence: fence(4, 1 << 40),
        },
        Event::WatchFired {
            session: SessionId(2),
            watch: session::WatchId(u32::MAX),
            result: Err(Errno::EIO),
        },
        Event::WatchFired {
            session: SessionId(2),
            watch: session::WatchId(0),
            result: Ok(()),
        },
        Event::Hold(SessionId(2)),
        Event::Resume(SessionId(2)),
        Event::DisplayTimelineSignalled {
            session: SessionId(2),
            token: DisplayToken([0xab; 16]),
            point: 99,
        },
        Event::QueueBanned {
            session: SessionId(2),
            queue: fence(4, 1).queue,
        },
    ] {
        let mut frame = Vec::new();
        event.encode(&mut frame).unwrap();
        assert!(frame.len() <= EVENT_LEN);
        assert_eq!(Event::decode(&mut frame), Ok(event));
    }
}

#[test]
fn a_fence_event_names_a_queue_and_a_point() {
    let event = Event::FenceSignalled {
        session: SessionId(2),
        fence: fence(4, 1),
    };
    for field in [4, 8] {
        let mut frame = Vec::new();
        event.encode(&mut frame).unwrap();
        frame[HEADER_LEN + field..HEADER_LEN + field + 4].fill(0);
        assert_eq!(Event::decode(&mut frame), Err(WireError::Malformed));
    }
}

#[test]
fn a_display_timeline_event_rejects_zero_token_and_reserved_bytes() {
    let mut zero_token = Vec::new();
    Event::DisplayTimelineSignalled {
        session: SessionId(2),
        token: DisplayToken::ZERO,
        point: 1,
    }
    .encode(&mut zero_token)
    .unwrap();
    assert_eq!(Event::decode(&mut zero_token), Err(WireError::Malformed));

    let mut reserved = Vec::new();
    Event::DisplayTimelineSignalled {
        session: SessionId(2),
        token: DisplayToken([1; 16]),
        point: 1,
    }
    .encode(&mut reserved)
    .unwrap();
    reserved[HEADER_LEN + 4] = 1;
    assert_eq!(Event::decode(&mut reserved), Err(WireError::Malformed));
}

#[test]
fn a_queue_banned_event_names_a_queue() {
    let mut frame = Vec::new();
    Event::QueueBanned {
        session: SessionId(2),
        queue: fence(4, 1).queue,
    }
    .encode(&mut frame)
    .unwrap();
    frame[HEADER_LEN + 4..HEADER_LEN + 8].fill(0);
    assert_eq!(Event::decode(&mut frame), Err(WireError::Malformed));
}
