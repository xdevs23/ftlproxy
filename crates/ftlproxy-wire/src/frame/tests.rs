// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use crate::tests::request_frame;
use crate::{HEADER_LEN, Request, RequestId, WireError, frame_len, frame_request};

#[test]
fn the_header_gives_the_frame_length() {
    let frame = request_frame(&Request::Hello { version: 1 }, 0);
    assert_eq!(frame_len(&frame[..HEADER_LEN]), Ok(frame.len()));
    assert_eq!(
        frame_len(&frame[..HEADER_LEN - 1]),
        Err(WireError::Truncated)
    );
}

#[test]
fn the_header_gives_the_request_of_the_frame() {
    let frame = request_frame(&Request::Hello { version: 1 }, 42);
    assert_eq!(frame_request(&frame[..HEADER_LEN]), Ok(RequestId(42)));
    assert_eq!(
        frame_request(&frame[..HEADER_LEN - 1]),
        Err(WireError::Truncated)
    );
}

#[test]
fn a_frame_must_hold_exactly_its_payload() {
    let mut frame = request_frame(&Request::Hello { version: 1 }, 0);
    let len = frame.len();
    assert_eq!(
        Request::decode(&mut frame[..len - 1]),
        Err(WireError::Truncated)
    );
    frame.push(0);
    assert_eq!(Request::decode(&mut frame), Err(WireError::Trailing));
}
