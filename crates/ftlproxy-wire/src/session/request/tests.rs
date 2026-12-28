// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

use crate::session;
use crate::tests::{assert_same, created_vm, fence, object, queue_watch, timeline, watch};
use crate::{HEADER_LEN, RequestId, WireError};

#[test]
fn session_requests_survive_encoding() {
    let range = session::Range {
        object: object(2),
        offset: 4096,
        len: 64,
    };
    let mut list = session::ChangeList::<Vec<u8>>::new();
    list.push(object(2), 8, &[7; 12]).unwrap();
    list.push(object(3), 64, &[]).unwrap();
    let mut ranges = session::RangeList::<Vec<u8>>::new();
    ranges.push(range).unwrap();
    ranges
        .push(session::Range {
            object: object(5),
            ..range
        })
        .unwrap();
    let requests: [session::SessionRequest<&[u8]>; 16] = [
        session::SessionRequest::Call {
            nr: 0x41,
            args: &[1, 2, 3, 4],
            segments: &[1, 0, 0, 0, 9],
            max_return_segments: 4096,
        },
        session::SessionRequest::Read(range),
        session::SessionRequest::Write(list.shared()),
        session::SessionRequest::ReadChanged(ranges.shared()),
        session::SessionRequest::Watch(watch()),
        session::SessionRequest::WatchQueue(queue_watch()),
        session::SessionRequest::WatchFile(session::WatchId(u32::MAX)),
        session::SessionRequest::CancelWatch {
            watch: session::WatchId(5),
        },
        session::SessionRequest::Export(object(7)),
        session::SessionRequest::Import(session::ExportId(u32::MAX)),
        session::SessionRequest::ExportTimeline,
        session::SessionRequest::SignalTimeline {
            timeline: timeline(4),
            point: 12,
            after: None,
        },
        session::SessionRequest::SignalTimeline {
            timeline: timeline(4),
            point: 13,
            after: Some(fence(2, 99)),
        },
        session::SessionRequest::WatchTimeline {
            timeline: timeline(4),
            point: 20,
        },
        session::SessionRequest::DefaultBindQueue(session::SessionVm::OfFile),
        session::SessionRequest::DefaultBindQueue(created_vm(u32::MAX)),
    ];
    for request in requests {
        let mut frame = Vec::new();
        request.encode(RequestId(6), &mut frame).unwrap();
        let (id, decoded) = session::SessionRequest::decode(&mut frame).unwrap();
        assert_eq!(id, RequestId(6));
        assert_same(decoded, request);
    }
}

#[test]
fn a_session_request_for_object_0_does_not_decode() {
    let read = session::SessionRequest::<&[u8]>::Read(session::Range {
        object: object(1),
        offset: 0,
        len: 8,
    });
    let mut frame = Vec::new();
    read.encode(RequestId(6), &mut frame).unwrap();
    frame[HEADER_LEN] = 0;
    assert_eq!(
        session::SessionRequest::decode(&mut frame),
        Err(WireError::Malformed)
    );
}

#[test]
fn an_export_of_object_0_does_not_decode() {
    let mut frame = Vec::new();
    session::SessionRequest::<&[u8]>::Export(object(1))
        .encode(RequestId(1), &mut frame)
        .unwrap();
    frame[HEADER_LEN] = 0;
    assert_eq!(
        session::SessionRequest::decode(&mut frame),
        Err(WireError::Malformed)
    );
}

#[test]
fn malformed_timeline_requests_do_not_decode() {
    let mut frame = Vec::new();
    session::SessionRequest::<&[u8]>::WatchTimeline {
        timeline: timeline(1),
        point: 5,
    }
    .encode(RequestId(1), &mut frame)
    .unwrap();
    frame[HEADER_LEN] = 0;
    assert_eq!(
        session::SessionRequest::decode(&mut frame),
        Err(WireError::Malformed)
    );

    let mut frame = Vec::new();
    session::SessionRequest::<&[u8]>::SignalTimeline {
        timeline: timeline(1),
        point: 5,
        after: Some(fence(2, 3)),
    }
    .encode(RequestId(1), &mut frame)
    .unwrap();
    frame[HEADER_LEN + 16..HEADER_LEN + 24].fill(0);
    assert_eq!(
        session::SessionRequest::decode(&mut frame),
        Err(WireError::Malformed)
    );
}
