// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::message::tests::session_object;
use crate::session;
use crate::tests::fence;
use crate::{EVENT_LEN, Errno, Event, HEADER_LEN, Loss, SessionId, WireError};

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
