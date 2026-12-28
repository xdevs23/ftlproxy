// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeSet, HashMap, HashSet};
use std::num::NonZeroU64;

use ftlproxy_executor::{CallError, Session};
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::session::{
    Compare, Executed, ExportId, Fence, ObjectId, QueueId, QueueWatch, SessionEvent, SessionReply,
    SessionRequest, Watch, WatchId, push_change,
};
use ftlproxy_wire::{Called, Errno, SessionId};
use zerocopy::FromBytes;

use ftlproxy_xe::nr::{EXEC, EXEC_QUEUE_CREATE, GEM_CREATE, VM_CREATE};

use crate::recorded_requests::RecordedRequests;

pub(super) const QUEUE: u32 = 3;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RecordedRequest {
    Call(u32),
    Write(Vec<(u32, u64, Vec<u8>)>),
    Read(u32, u64, u32),
    ReadChanged(Vec<u32>),
    Watch(Watch),
    WatchQueue(QueueWatch),
    WatchFile(WatchId),
    Cancel(WatchId),
    Hold(Vec<u8>),
    Resume(Vec<u8>),
    Export(u32),
    Import(ExportId),
}

#[derive(Default)]
pub(super) struct RecordingSession {
    pub(super) seen: RecordedRequests<RecordedRequest>,
    objects: u32,
    pub(super) vms: u32,
    pub(super) queues: HashMap<u32, u32>,
    pub(super) points: u64,
    pub(super) long_running: HashSet<u32>,
    changes: HashMap<u32, (u64, Vec<u8>)>,
    pub(super) ended: HashSet<QueueId>,
    pub(super) refused_reads: Option<Errno>,
}

impl RecordingSession {
    pub(super) fn change(&mut self, object: u32, change: (u64, Vec<u8>)) {
        let unread = self.changes.insert(object, change);
        assert_eq!(
            unread, None,
            "{object} still has changes that were not read"
        );
    }
}

impl RecordingSession {
    fn call(&mut self, nr: u32, args: &[u8]) -> SessionReply<Vec<u8>> {
        self.seen.push(RecordedRequest::Call(nr));
        let mut args = args.to_vec();
        let mut fence = None;
        if nr == GEM_CREATE {
            self.objects += 1;
            DrmXeGemCreate::mut_from_bytes(&mut args).unwrap().handle = self.objects;
        } else if nr == VM_CREATE {
            let create = DrmXeVmCreate::mut_from_bytes(&mut args).unwrap();
            create.vm_id = 7 + self.vms;
            self.vms += 1;
            if create.flags & DRM_XE_VM_CREATE_FLAG_LR_MODE != 0 {
                assert!(self.long_running.insert(create.vm_id));
            }
        } else if nr == EXEC_QUEUE_CREATE {
            let create = DrmXeExecQueueCreate::mut_from_bytes(&mut args).unwrap();
            create.exec_queue_id = QUEUE + u32::try_from(self.queues.len()).unwrap();
            let replaced = self.queues.insert(create.exec_queue_id, create.vm_id);
            assert_eq!(replaced, None);
        } else if nr == EXEC {
            let queue = DrmXeExec::ref_from_bytes(&args).unwrap().exec_queue_id;
            if !self.long_running.contains(&self.queues[&queue]) {
                self.points += 1;
                fence = Some(Fence {
                    queue: QueueId::new(queue).unwrap(),
                    point: NonZeroU64::new(self.points).unwrap(),
                });
            }
        }
        SessionReply::Executed(Executed {
            called: Called {
                result: Ok(Vec::new()),
                args,
            },
            fence,
            banned_queue: None,
        })
    }
}

impl Session for RecordingSession {
    fn id(&self) -> SessionId {
        SessionId(1)
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        match request {
            SessionRequest::Call { nr, args, .. } => Ok(self.call(nr, args)),
            SessionRequest::Write(changes) => {
                let changes = changes.iter().map(|change| {
                    let bytes = change.bytes.to_vec();
                    (change.object.get(), change.offset, bytes)
                });
                self.seen.push(RecordedRequest::Write(changes.collect()));
                Ok(SessionReply::Done)
            }
            SessionRequest::Read(range) => {
                let seen = RecordedRequest::Read(range.object.get(), range.offset, range.len);
                self.seen.push(seen);
                Ok(SessionReply::Bytes(vec![5; range.len as usize]))
            }
            SessionRequest::ReadChanged(ranges) => {
                let ranges: Vec<_> = ranges.iter().collect();
                let mut objects: Vec<u32> = ranges.iter().map(|range| range.object.get()).collect();
                objects.dedup();
                self.seen.push(RecordedRequest::ReadChanged(objects));
                if let Some(errno) = self.refused_reads {
                    return Err(CallError::Refused(errno));
                }
                let mut list = Vec::new();
                for range in ranges {
                    if let Some((offset, bytes)) = self.changes.remove(&range.object.get()) {
                        let len = u32::try_from(bytes.len()).unwrap();
                        push_change(&mut list, range.object, offset, len)
                            .unwrap()
                            .copy_from_slice(&bytes);
                    }
                }
                Ok(SessionReply::Changes(list))
            }
            SessionRequest::Watch(watch) => {
                self.seen.push(RecordedRequest::Watch(watch));
                Ok(SessionReply::Done)
            }
            SessionRequest::WatchQueue(watch) => {
                self.seen.push(RecordedRequest::WatchQueue(watch));
                if self.ended.contains(&watch.queue) {
                    return Err(CallError::Refused(Errno::EIO));
                }
                Ok(SessionReply::Done)
            }
            SessionRequest::WatchFile(watch) => {
                self.seen.push(RecordedRequest::WatchFile(watch));
                Ok(SessionReply::Done)
            }
            SessionRequest::CancelWatch { watch } => {
                self.seen.push(RecordedRequest::Cancel(watch));
                Ok(SessionReply::Done)
            }
            SessionRequest::Export(object) => {
                self.seen.push(RecordedRequest::Export(object.get()));
                Ok(SessionReply::Exported(ExportId(object.get())))
            }
            SessionRequest::Import(export) => {
                self.seen.push(RecordedRequest::Import(export));
                self.objects += 1;
                Ok(SessionReply::Imported(ObjectId::new(self.objects).unwrap()))
            }
            SessionRequest::ExportTimeline
            | SessionRequest::SignalTimeline { .. }
            | SessionRequest::WatchTimeline { .. }
            | SessionRequest::DefaultBindQueue(_) => Err(CallError::Refused(Errno::EOPNOTSUPP)),
        }
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

pub(super) fn point(point: u64) -> Fence {
    Fence {
        queue: QueueId::new(QUEUE).unwrap(),
        point: NonZeroU64::new(point).unwrap(),
    }
}

pub(super) fn read_changed(seen: Vec<RecordedRequest>) -> BTreeSet<u32> {
    let objects = |seen| match seen {
        RecordedRequest::ReadChanged(objects) => objects,
        other => panic!("{other:?} reads no changes"),
    };
    seen.into_iter().flat_map(objects).collect()
}

pub(super) fn completion(
    id: u32,
    object: u32,
    offset: u64,
    value: u64,
    queue: QueueId,
) -> RecordedRequest {
    RecordedRequest::Watch(Watch {
        watch: WatchId(id),
        object: ObjectId::new(object).unwrap(),
        offset,
        value,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: Some(queue),
    })
}

pub(super) fn fired(id: u32, result: Result<(), Errno>) -> SessionEvent {
    SessionEvent::WatchFired {
        watch: WatchId(id),
        result,
    }
}
