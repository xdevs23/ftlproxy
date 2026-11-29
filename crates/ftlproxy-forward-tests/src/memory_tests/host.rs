// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU64;

use ftlproxy_guest::wait::{Slept, Target, WatchState};
use ftlproxy_guest::{Backend, Wait, Waits};
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::pages::{Entries, PageRun};
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{Executed, Fence, WatchId};
use ftlproxy_wire::{Called, Errno, Reply, Request, RequestId, SessionId, SessionObject};
use ftlproxy_xe::nr::GEM_MMAP_OFFSET;
use ftlproxy_xe::testing::{
    EXEC, EXEC_QUEUE_CREATE, EXEC_QUEUE_DESTROY, GEM_CREATE, VM_BIND, VM_CREATE, VM_DESTROY,
};
use zerocopy::FromBytes;

use super::{FIRST_ID, POINT, QUEUE, VM, queue_id};

pub(super) struct Sent {
    pub(super) args: Vec<u8>,
    pub(super) segments: Vec<Vec<u8>>,
    pub(super) pages: Vec<Vec<PageRun>>,
    pub(super) wait: Wait,
}

#[derive(Default)]
pub(super) struct Host {
    pub(super) sent: Vec<Sent>,
    objects: u32,
    pub(super) failure: Option<Errno>,
    pub(super) failing: Option<u32>,
    pub(super) refuses_hint: Option<Errno>,
    pub(super) pointless: bool,
    pub(super) woken: usize,
    request: Vec<u8>,
    reply: Vec<u8>,
}

impl Backend for Host {
    fn session(&mut self) -> Result<SessionId, Errno> {
        Ok(SessionId(4))
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        _: usize,
        wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        self.request.clear();
        request.encode(RequestId(1), &mut self.request).unwrap();
        let (id, Request::Call(call)) = Request::decode(&mut self.request).unwrap() else {
            panic!("only calls reach this host");
        };
        let mut args = call.args.to_vec();
        let sent = Sent {
            args: args.clone(),
            segments: Segments::new(call.segments)
                .map(|segment| segment.unwrap().to_vec())
                .collect(),
            pages: Entries::new(call.pages)
                .map(|entry| entry.unwrap().collect())
                .collect(),
            wait,
        };
        let failure = self
            .failure
            .filter(|_| self.failing.is_none_or(|nr| nr == call.nr));
        let result = match (failure, call.nr) {
            (Some(errno), _) => Err(errno),
            (None, GEM_CREATE) => {
                let create = DrmXeGemCreate::mut_from_bytes(&mut args).unwrap();
                let hinted = create.flags & DRM_XE_GEM_CREATE_FLAG_NO_COMPRESSION != 0;
                if let Some(refused) = self.refuses_hint.filter(|_| hinted) {
                    Err(refused)
                } else {
                    create.handle = FIRST_ID + self.objects;
                    self.objects += 1;
                    Ok(())
                }
            }
            (None, VM_CREATE) => {
                DrmXeVmCreate::mut_from_bytes(&mut args).unwrap().vm_id = VM;
                Ok(())
            }
            (None, EXEC_QUEUE_CREATE) => {
                let create = DrmXeExecQueueCreate::mut_from_bytes(&mut args).unwrap();
                create.exec_queue_id = QUEUE;
                Ok(())
            }
            (None, VM_DESTROY | VM_BIND | EXEC_QUEUE_DESTROY | EXEC) => Ok(()),
            (None, GEM_MMAP_OFFSET) => panic!("the guest handles GEM_MMAP_OFFSET itself"),
            (None, nr) => panic!("no call {nr} reaches this host"),
        };
        self.sent.push(sent);
        self.reply.clear();
        let called = Called {
            result: result.map(|()| &[][..]),
            args: &args[..],
        };
        let point = (call.nr == EXEC && !self.pointless).then(|| Fence {
            queue: queue_id(QUEUE),
            point: NonZeroU64::new(POINT).unwrap(),
        });
        let executed = Executed {
            called,
            fence: point,
        };
        Reply::Called(executed).encode(id, &mut self.reply).unwrap();
        Ok(Reply::decode(&mut self.reply).unwrap().1)
    }

    fn wake(&mut self) {
        self.woken += 1;
    }
}

impl Waits for Host {
    fn opened(&mut self) -> Result<Option<SessionId>, Errno> {
        unreachable!("the tests wait for no user fence")
    }

    fn woken(&mut self) -> u64 {
        unreachable!("the tests wait for no user fence")
    }

    fn sleep(&mut self, _: u64, _: u64) -> Slept {
        unreachable!("the tests wait for no user fence")
    }

    fn ticks(&mut self, _: i64, _: bool) -> u64 {
        unreachable!("the tests wait for no user fence")
    }

    fn mapped(&mut self, _: u64) -> Option<(SessionObject, u64)> {
        unreachable!("the tests wait for no user fence")
    }

    fn watch(&mut self, _: Target) -> Result<WatchId, Errno> {
        unreachable!("the tests wait for no user fence")
    }

    fn state(&mut self, _: SessionId, _: WatchId) -> Option<WatchState> {
        unreachable!("the tests wait for no user fence")
    }

    fn cancel(&mut self, _: SessionId, _: WatchId) {
        unreachable!("the tests wait for no user fence")
    }
}
