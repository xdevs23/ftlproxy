// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::session::SessionOpen;
use crate::tests::request_frame;
use crate::{ClientToken, Request, RequestId, SessionFile, WireError};

#[test]
fn the_opening_of_a_session_stream_survives_encoding() {
    let open = SessionOpen {
        client: ClientToken(0x0123_4567_89ab_cdef),
        file: SessionFile::Character(2),
    };
    let mut frame = Vec::new();
    open.encode(RequestId(3), &mut frame).unwrap();
    assert_eq!(SessionOpen::decode(&mut frame), Ok((RequestId(3), open)));
}

#[test]
fn a_guest_request_does_not_open_a_session_stream() {
    let mut frame = request_frame(
        &Request::OpenSession {
            file: SessionFile::Render,
        },
        1,
    );
    assert!(matches!(
        SessionOpen::decode(&mut frame),
        Err(WireError::UnexpectedKind(_))
    ));
}
