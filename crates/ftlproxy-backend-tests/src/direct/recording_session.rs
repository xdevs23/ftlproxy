// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use ftlproxy_executor::{
    BindCall, CallError, InProcess, MemoryBind, MemoryChange, MemoryError, MemoryWatch, ObjectFile,
    ObjectFileError, Session,
};
use ftlproxy_host_driver::bind::MemoryBindError;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::session::{
    Executed, ExportId, Fence, ObjectId, QueueId, SessionReply, SessionRequest, SessionVm, Watch,
};
use ftlproxy_wire::{Called, Errno, SessionId};
use ftlproxy_xe::nr::{EXEC, EXEC_QUEUE_CREATE, GEM_CREATE, VM_CREATE};
use rustix::fs::{MemfdFlags, memfd_create};
use zerocopy::FromBytes;

use super::PAGE;
use crate::recorded_requests::RecordedRequests;

const QUEUE: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecordedRequest {
    Call(u32),
    Bind {
        /// The address in the VM, the offset in guest RAM and the length of each run of pages.
        runs: Vec<(u64, usize, usize)>,
        unmaps: Vec<Range<u64>>,
        operations: u32,
    },
    Unbind(SessionVm, Range<u64>),
    DrainBinds,
    MemoryWatch(usize),
    Watch,
    Read,
    Write,
    Export(ObjectId),
    Import(ExportId),
}

pub(super) struct RecordingSession {
    seen: RecordedRequests<RecordedRequest>,
    objects: u32,
    file: Option<Arc<std::fs::File>>,
    offset_error: Arc<Mutex<Option<Errno>>>,
}

impl RecordingSession {
    pub(super) fn new(
        offset_error: Arc<Mutex<Option<Errno>>>,
    ) -> (Self, RecordedRequests<RecordedRequest>) {
        let executor = Self {
            seen: RecordedRequests::default(),
            objects: 0,
            file: None,
            offset_error,
        };
        let seen = executor.seen.clone();
        (executor, seen)
    }
}

impl Session for RecordingSession {
    fn id(&self) -> SessionId {
        SessionId(1)
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        match request {
            SessionRequest::Call { nr, args, .. } => {
                self.seen.push(RecordedRequest::Call(nr));
                let mut args = args.to_vec();
                let mut fence = None;
                match nr {
                    GEM_CREATE => {
                        self.objects += 100;
                        DrmXeGemCreate::mut_from_bytes(&mut args).unwrap().handle = self.objects;
                    }
                    VM_CREATE => {
                        DrmXeVmCreate::mut_from_bytes(&mut args).unwrap().vm_id = 7;
                    }
                    EXEC_QUEUE_CREATE => {
                        DrmXeExecQueueCreate::mut_from_bytes(&mut args)
                            .unwrap()
                            .exec_queue_id = QUEUE;
                    }
                    EXEC => {
                        fence = Some(Fence {
                            queue: QueueId::new(QUEUE).unwrap(),
                            point: NonZeroU64::MIN,
                        });
                    }
                    _ => {}
                }
                Ok(SessionReply::Executed(Executed {
                    called: Called {
                        result: Ok(Vec::new()),
                        args,
                    },
                    fence,
                    banned_queue: None,
                }))
            }
            SessionRequest::Watch(_) => {
                self.seen.push(RecordedRequest::Watch);
                Ok(SessionReply::Done)
            }
            SessionRequest::Read(_) | SessionRequest::ReadChanged(_) => {
                self.seen.push(RecordedRequest::Read);
                Err(CallError::Refused(Errno::EIO))
            }
            SessionRequest::Write(_) => {
                self.seen.push(RecordedRequest::Write);
                Err(CallError::Refused(Errno::EIO))
            }
            SessionRequest::Export(object) => {
                self.seen.push(RecordedRequest::Export(object));
                Ok(SessionReply::Exported(ExportId(object.get())))
            }
            SessionRequest::Import(export) => {
                self.seen.push(RecordedRequest::Import(export));
                self.objects += 100;
                Ok(SessionReply::Imported(ObjectId::new(self.objects).unwrap()))
            }
            _ => Ok(SessionReply::Done),
        }
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        self.seen.push(RecordedRequest::DrainBinds);
        Ok(())
    }
}

impl InProcess for RecordingSession {
    fn bind_memory(&mut self, _: MemoryBind) -> Result<(), MemoryError> {
        Err(MemoryError::Bind(MemoryBindError::NoCoherentMapping))
    }

    fn bind_call(&mut self, call: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        let bind = DrmXeVmBind::ref_from_bytes(call.args).unwrap();
        let mut runs = Vec::new();
        let mut unmaps = Vec::new();
        for change in call.changes {
            match change {
                MemoryChange::Map { run, .. } => runs.push((run.addr, run.offset, run.len)),
                MemoryChange::Unmap(range) => unmaps.push(range),
            }
        }
        self.seen.push(RecordedRequest::Bind {
            runs,
            unmaps,
            operations: bind.num_binds,
        });
        match self.run(SessionRequest::Call {
            nr: call.nr,
            args: call.args,
            segments: call.segments,
            max_return_segments: call.max_return_segments,
        })? {
            SessionReply::Executed(executed) => Ok(executed),
            _ => unreachable!(),
        }
    }

    fn watch_memory(&mut self, _: Watch, memory: MemoryWatch) -> Result<(), CallError> {
        self.seen.push(RecordedRequest::MemoryWatch(memory.offset));
        Ok(())
    }

    fn unbind(&mut self, vm: SessionVm, addr: u64, len: u64) -> Result<(), MemoryError> {
        self.seen
            .push(RecordedRequest::Unbind(vm, addr..addr + len));
        Ok(())
    }

    fn object_file(&mut self, _: ObjectId) -> Result<ObjectFile, ObjectFileError> {
        let error = *self
            .offset_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(errno) = error {
            return Err(ObjectFileError::Offset(errno));
        }
        let file = self.file.get_or_insert_with(|| {
            let file = std::fs::File::from(
                memfd_create("direct-region-test", MemfdFlags::CLOEXEC).unwrap(),
            );
            file.set_len(16 * PAGE).unwrap();
            Arc::new(file)
        });
        Ok(ObjectFile {
            file: file.clone(),
            offset: 0,
            len: 16 * PAGE,
        })
    }
}
