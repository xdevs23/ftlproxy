// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::session::ExportId;
use crate::tests::{assert_same, device, request_frame};
use crate::{
    ClientToken, ControlReply, ControlRequest, Errno, Health, Request, RequestId, Status, WireError,
};

#[test]
fn control_messages_survive_encoding() {
    for request in [
        ControlRequest::Hello { version: 1 },
        ControlRequest::Status,
        ControlRequest::ReleaseExport(ExportId(6)),
    ] {
        let mut frame = Vec::new();
        request.encode(RequestId(4), &mut frame).unwrap();
        assert_eq!(
            ControlRequest::decode(&mut frame),
            Ok((RequestId(4), request))
        );
    }
    let replies: [ControlReply<&[u8]>; 4] = [
        ControlReply::Device {
            client: ClientToken(u64::MAX),
            device: device(),
        },
        ControlReply::Released,
        ControlReply::Status(Status {
            version: 1,
            sessions: 3,
            health: Health::Lost,
        }),
        ControlReply::Failed(Errno::EPROTO),
    ];
    for reply in replies {
        let mut frame = Vec::new();
        reply.encode(RequestId(5), &mut frame).unwrap();
        let (id, decoded) = ControlReply::decode(&mut frame).unwrap();
        assert_eq!(id, RequestId(5));
        assert_same(decoded, reply);
    }
}

#[test]
fn a_frame_decodes_only_in_its_protocol() {
    let mut frame = Vec::new();
    ControlRequest::Status
        .encode(RequestId(0), &mut frame)
        .unwrap();
    assert!(matches!(
        Request::decode(&mut frame),
        Err(WireError::UnexpectedKind(_))
    ));
    let mut frame = request_frame(&Request::Hello { version: 1 }, 0);
    assert!(matches!(
        ControlRequest::decode(&mut frame),
        Err(WireError::UnexpectedKind(_))
    ));
}
