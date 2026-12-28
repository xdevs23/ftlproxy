// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU64;

use ftlproxy_core::walk::Completion;
use ftlproxy_file_vm_stand_in::uapi::{
    BatchInfo, IOCTL_RECORD_SUBMIT, RECORD_KIND_BATCH, RECORD_KIND_SIGNAL, RECORD_KIND_WAIT,
    RecordSubmit, RecordSubmitIn, RecordSubmitOut, SubmitRecord, SyncPoint,
};
use ftlproxy_guest::Submitted;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::Fence;
use zerocopy::{FromBytes, IntoBytes};

use super::FileVmSetup;
use crate::memory_tests::{CREATOR, FIRST_ID, POINT, QUEUE, queue_id};

fn write_record_submit_records(setup: &mut FileVmSetup, obj: u32) -> (u64, u64) {
    let batch_ptr = setup.write_at(
        0x100,
        &[BatchInfo {
            handle: obj,
            pad: 0,
            address: 0x10_0000,
        }],
    );
    let waits_ptr = setup.write_at(
        0x140,
        &[
            SyncPoint {
                handle: 10,
                pad: 0,
                point: 4,
            },
            SyncPoint {
                handle: 11,
                pad: 0,
                point: 5,
            },
            SyncPoint {
                handle: 12,
                pad: 0,
                point: 6,
            },
        ],
    );
    let signal_ptr = setup.write_at(
        0x1C0,
        &[SyncPoint {
            handle: 20,
            pad: 0,
            point: 1,
        }],
    );

    let rec0 = setup.write_at(
        0x200,
        &SubmitRecord {
            kind: RECORD_KIND_BATCH,
            count: 1,
            payload: batch_ptr,
        },
    );
    let rec1 = setup.write_at(
        0x220,
        &SubmitRecord {
            kind: RECORD_KIND_WAIT,
            count: 3,
            payload: waits_ptr,
        },
    );
    let rec2 = setup.write_at(
        0x240,
        &SubmitRecord {
            kind: RECORD_KIND_SIGNAL,
            count: 1,
            payload: signal_ptr,
        },
    );
    let table_ptr = setup.write_at(0x280, &[rec0, rec1, rec2]);
    let signal_only_table = setup.write_at(0x2C0, &[rec2]);
    (table_ptr, signal_only_table)
}

#[test]
fn record_list_exec_handles_syncs_collects_all_waits_and_preserves_union_output() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let queue = setup.queue().unwrap();
    let obj = setup.create(0);

    assert_eq!(
        setup.file.pending.insert(
            11,
            Fence {
                queue: queue_id(7),
                point: NonZeroU64::new(3).unwrap(),
            },
        ),
        None
    );
    assert_eq!(
        setup.file.pending.insert(
            12,
            Fence {
                queue: queue_id(8),
                point: NonZeroU64::new(9).unwrap(),
            },
        ),
        None
    );

    let (table_ptr, _) = write_record_submit_records(&mut setup, obj);
    let seq = 0x0000_0009_0000_0042;
    setup.host.record_submit_seq = seq;

    let input = RecordSubmitIn {
        queue,
        num_records: 3,
        records: table_ptr,
    };
    let mut arg = RecordSubmit::read_from_bytes(input.as_bytes()).unwrap();
    setup.forward(IOCTL_RECORD_SUBMIT, &mut arg).unwrap();

    let sent = setup.host.sent.last().unwrap();
    let sent_in = RecordSubmitIn::read_from_bytes(&sent.args).unwrap();
    assert_eq!(
        (sent_in.queue, sent_in.num_records, sent_in.records),
        (queue, 2, 0)
    );
    assert_eq!(sent.segments.len(), 3);
    let sent_recs = <[SubmitRecord; 2]>::read_from_bytes(&sent.segments[0]).unwrap();
    assert_eq!(
        sent_recs,
        [
            SubmitRecord {
                kind: RECORD_KIND_BATCH,
                count: 1,
                payload: 0,
            },
            SubmitRecord {
                kind: RECORD_KIND_WAIT,
                count: 2,
                payload: 0,
            },
        ]
    );
    let sent_batch = <[BatchInfo; 1]>::read_from_bytes(&sent.segments[1]).unwrap();
    assert_eq!(sent_batch[0].handle, FIRST_ID);
    let sent_waits = <[SyncPoint; 2]>::read_from_bytes(&sent.segments[2]).unwrap();
    assert_eq!(
        sent_waits,
        [
            SyncPoint {
                handle: 7,
                pad: 0,
                point: 3,
            },
            SyncPoint {
                handle: 8,
                pad: 0,
                point: 9,
            },
        ]
    );
    assert_eq!(setup.file.waited, [(10, Some(4))]);
    assert_eq!(setup.file.signalled, [(20, Some(1))]);
    assert_eq!(
        setup.file.signalled_with,
        Some(Submitted::Running {
            session: CREATOR,
            fence: Fence {
                queue: queue_id(QUEUE),
                point: NonZeroU64::new(POINT).unwrap(),
            },
        })
    );

    let out = RecordSubmitOut::read_from_bytes(&arg.as_bytes()[..8]).unwrap();
    assert_eq!(out.seq, seq, "union output scalar preserved");
    let after = RecordSubmitIn::read_from_bytes(arg.as_bytes()).unwrap();
    assert_eq!(after.records, table_ptr, "non-overlapping pointer restored");
}

#[test]
fn record_list_exec_handles_all_sync_submission_and_restores_input_on_failure() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let queue = setup.queue().unwrap();
    let obj = setup.create(0);
    let (table_ptr, signal_only_table) = write_record_submit_records(&mut setup, obj);

    let seq = 0x0000_0005_0000_0099;
    setup.host.record_submit_seq = seq;
    let signal_only_in = RecordSubmitIn {
        queue,
        num_records: 1,
        records: signal_only_table,
    };
    let mut signal_only = RecordSubmit::read_from_bytes(signal_only_in.as_bytes()).unwrap();
    setup
        .forward(IOCTL_RECORD_SUBMIT, &mut signal_only)
        .unwrap();
    let sent = setup.host.sent.last().unwrap();
    assert_eq!(sent.segments, Vec::<Vec<u8>>::new());
    let out = RecordSubmitOut::read_from_bytes(&signal_only.as_bytes()[..8]).unwrap();
    assert_eq!(out.seq, seq);
    assert_eq!(
        RecordSubmitIn::read_from_bytes(signal_only.as_bytes())
            .unwrap()
            .records,
        signal_only_table
    );

    setup.host.fail_next = Some(Errno::ENOMEM);
    let input = RecordSubmitIn {
        queue,
        num_records: 3,
        records: table_ptr,
    };
    let mut failed = RecordSubmit::read_from_bytes(input.as_bytes()).unwrap();
    assert_eq!(
        setup.forward(IOCTL_RECORD_SUBMIT, &mut failed),
        Err(Errno::ENOMEM)
    );
    assert_eq!(
        RecordSubmitIn::read_from_bytes(failed.as_bytes()).unwrap(),
        input
    );
}
