// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use crate::message::tests::session_object;
use crate::session;
use crate::tests::{Limited, assert_same, queue_watch, request_frame, watch};
use crate::{
    CANCEL_WATCH_LEN, Call, HEADER_LEN, HOLD_ACK_LEN, OBJECT_REQUEST_LEN, OutOfMemory, Request,
    RequestId, SHARE_REQUEST_LEN, SessionId, ShareId, WireError, call_len,
};

#[test]
fn requests_survive_encoding() {
    let requests: [Request<&[u8]>; 14] = [
        Request::Hello { version: 1 },
        Request::OpenSession,
        Request::CloseSession {
            session: SessionId(3),
        },
        Request::Call(Call {
            session: SessionId(3),
            nr: 0x40,
            args: &[1, 2, 3, 4],
            segments: &[2, 0, 0, 0, 9, 9],
            pages: &[
                1, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0,
            ],
        }),
        Request::MapRegion(session_object(3, 5)),
        Request::ReleaseAck(session_object(3, 5)),
        Request::ReleaseRegion,
        Request::Watch {
            session: SessionId(3),
            watch: watch(),
        },
        Request::WatchQueue {
            session: SessionId(3),
            watch: queue_watch(),
        },
        Request::CancelWatch {
            session: SessionId(3),
            watch: session::WatchId(5),
        },
        Request::HoldAck(SessionId(3)),
        Request::Export {
            object: session_object(3, 5),
            share: ShareId(u64::MAX - 1),
        },
        Request::Import {
            session: SessionId(4),
            share: ShareId(1 << 40),
        },
        Request::ReleaseShare {
            exporter: SessionId(3),
            share: ShareId(7),
        },
    ];
    for (id, request) in requests.iter().enumerate() {
        let mut frame = request_frame(request, id as u64);
        let (decoded_id, decoded) = Request::decode(&mut frame).unwrap();
        assert_eq!(decoded_id, RequestId(id as u64));
        assert_same(decoded, request);
    }
}

#[test]
fn call_len_is_the_length_of_the_frame() {
    let segments = [3, 0, 0, 0, 1, 2, 3];
    let pages = [0; 16];
    let call: Request<&[u8]> = Request::Call(Call {
        session: SessionId(1),
        nr: 0x40,
        args: &[0; 40],
        segments: &segments,
        pages: &pages,
    });
    let len = call_len(40, segments.len(), pages.len());
    assert_eq!(request_frame(&call, 0).len(), len);
}

#[test]
fn a_region_request_has_the_object_request_length() {
    let object = session_object(1, 2);
    for request in [
        Request::<&[u8]>::MapRegion(object),
        Request::ReleaseAck(object),
    ] {
        assert_eq!(request_frame(&request, 0).len(), OBJECT_REQUEST_LEN);
    }
}

#[test]
fn a_confirmation_of_a_hold_has_its_length() {
    let ack = Request::<&[u8]>::HoldAck(SessionId(1));
    assert_eq!(request_frame(&ack, 0).len(), HOLD_ACK_LEN);
}

#[test]
fn a_cancel_of_a_watch_has_the_cancel_length() {
    let cancel = Request::<&[u8]>::CancelWatch {
        session: SessionId(1),
        watch: session::WatchId(2),
    };
    assert_eq!(request_frame(&cancel, 0).len(), CANCEL_WATCH_LEN);
}

#[test]
fn a_region_request_for_object_0_does_not_decode() {
    let mut frame = request_frame(&Request::MapRegion(session_object(1, 1)), 0);
    frame[HEADER_LEN + 4] = 0;
    assert_eq!(Request::decode(&mut frame), Err(WireError::Malformed));
}

#[test]
fn a_frame_that_the_buffer_has_no_room_for_fails() {
    let call: Request<&[u8]> = Request::Call(Call {
        session: SessionId(3),
        nr: 0x40,
        args: &[1, 2, 3, 4],
        segments: &[2, 0, 0, 0, 9, 9],
        pages: &[],
    });
    let whole = request_frame(&call, 1).len();
    for room in [HEADER_LEN - 1, HEADER_LEN + 1, whole - 1] {
        let mut buffer = Limited::new(room);
        assert_eq!(call.encode(RequestId(1), &mut buffer), Err(OutOfMemory));
    }
    let mut buffer = Limited::new(whole);
    call.encode(RequestId(1), &mut buffer).unwrap();
    assert_eq!(&buffer[..], request_frame(&call, 1));
}

#[test]
fn a_share_request_has_the_share_request_length() {
    let share = ShareId(9);
    for request in [
        Request::<&[u8]>::Export {
            object: session_object(1, 2),
            share,
        },
        Request::Import {
            session: SessionId(2),
            share,
        },
        Request::ReleaseShare {
            exporter: SessionId(1),
            share,
        },
    ] {
        assert_eq!(request_frame(&request, 0).len(), SHARE_REQUEST_LEN);
    }
}

#[test]
fn an_export_of_object_0_does_not_decode() {
    let export = Request::<&[u8]>::Export {
        object: session_object(1, 1),
        share: ShareId(2),
    };
    let mut frame = request_frame(&export, 0);
    frame[HEADER_LEN + 4] = 0;
    assert_eq!(Request::decode(&mut frame), Err(WireError::Malformed));
}

#[test]
fn a_share_request_with_reserved_bytes_set_does_not_decode() {
    for request in [
        Request::<&[u8]>::Import {
            session: SessionId(2),
            share: ShareId(3),
        },
        Request::ReleaseShare {
            exporter: SessionId(2),
            share: ShareId(3),
        },
    ] {
        let mut frame = request_frame(&request, 0);
        frame[HEADER_LEN + 4] = 1;
        assert_eq!(Request::decode(&mut frame), Err(WireError::Malformed));
    }
}
