// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::tests::{object, request_frame};
use crate::{Reply, Request, RequestId, SessionFile, SessionId, SessionObject, WireError};

pub(super) fn reply_frame(reply: &Reply<&[u8]>, id: u64) -> Vec<u8> {
    let mut frame = Vec::new();
    reply.encode(RequestId(id), &mut frame).unwrap();
    frame
}

pub(super) fn session_object(session: u32, id: u32) -> SessionObject {
    SessionObject {
        session: SessionId(session),
        object: object(id),
    }
}

#[test]
fn a_frame_decodes_only_in_its_direction() {
    let mut frame = reply_frame(&Reply::SessionClosed, 0);
    assert!(matches!(
        Request::decode(&mut frame),
        Err(WireError::UnexpectedKind(_))
    ));
    let mut frame = request_frame(
        &Request::OpenSession {
            file: SessionFile::Render,
        },
        0,
    );
    assert!(matches!(
        Reply::decode(&mut frame),
        Err(WireError::UnexpectedKind(_))
    ));
}
