// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU64;
use std::collections::{BTreeMap, BTreeSet};

use ftlproxy_core::walk::Completion;
use ftlproxy_guest::share::Liveness;
use ftlproxy_guest::wait::{Slept, Target, WatchState};
use ftlproxy_guest::{Backend, Wait, Waits};
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::pages::{Entries, PageRun};
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{Executed, Fence, ObjectId, QueueId, SessionVm, VmId, WatchId};
use ftlproxy_wire::{Called, Errno, Reply, Request, RequestId, SessionId, SessionObject, ShareId};
use ftlproxy_xe::nr::GEM_MMAP_OFFSET;
use ftlproxy_xe::nr::{
    EXEC, EXEC_QUEUE_CREATE, EXEC_QUEUE_DESTROY, GEM_CREATE, VM_BIND, VM_CREATE, VM_DESTROY,
};
use zerocopy::FromBytes;

use super::file::{Ref, Session};
use super::{BIND_POINT, BIND_QUEUE, FIRST_ID, POINT, QUEUE, VM, queue_id};

pub(super) struct Sent {
    pub(super) session: SessionId,
    pub(super) args: Vec<u8>,
    pub(super) segments: Vec<Vec<u8>>,
    pub(super) pages: Vec<Vec<PageRun>>,
    pub(super) wait: Wait,
}

/// A request of the guest that shares an object between sessions.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Shared {
    Export(SessionObject, ShareId, Wait),
    Import(SessionId, ShareId, Wait),
    Release(SessionId, ShareId),
}

/// The sessions that the host has: every one that it did not lose.
#[derive(Default)]
pub(super) struct Lost(pub(super) BTreeSet<SessionId>);

impl Liveness for Lost {
    fn live(&self, session: SessionId) -> bool {
        !self.0.contains(&session)
    }
}

#[derive(Default)]
pub(super) struct Host {
    pub(super) session: Session,
    pub(super) lost: Lost,
    pub(super) sent: Vec<Sent>,
    pub(super) shared: Vec<Shared>,
    shares: BTreeMap<ShareId, SessionObject>,
    imported: BTreeSet<(SessionId, ShareId)>,
    pub(super) share_failure: Option<Errno>,
    pub(super) mapping: Option<(u64, Ref)>,
    pub(super) watched: Vec<Target>,
    objects: u32,
    pub(super) failure: Option<Errno>,
    pub(super) failing: Option<u32>,
    pub(super) refuses_hint: Option<Errno>,
    pub(super) pointless: bool,
    pub(super) banned_queue: Option<QueueId>,
    pub(super) woken: usize,
    vms: BTreeMap<(SessionId, u32), HostVm>,
    request: Vec<u8>,
    reply: Vec<u8>,
}

struct HostVm {
    completion: Completion,
    bind_queue: Option<QueueId>,
}

impl Backend for Host {
    fn session(&mut self) -> Result<SessionId, Errno> {
        let session = self.session.0;
        if self.lost.live(session) {
            Ok(session)
        } else {
            Err(Errno::ECANCELED)
        }
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        _: usize,
        wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        self.request.clear();
        request.encode(RequestId(1), &mut self.request).unwrap();
        let (id, request) = Request::decode(&mut self.request).unwrap();
        let call = match request {
            Request::Call(call) => call,
            Request::Export { object, share } => {
                self.shared.push(Shared::Export(object, share, wait));
                let reply = self.export(object, share);
                return Ok(self.reply(id, &reply));
            }
            Request::Import { session, share } => {
                self.shared.push(Shared::Import(session, share, wait));
                let reply = self.import(session, share);
                return Ok(self.reply(id, &reply));
            }
            Request::DefaultBindQueue { session, vm } => {
                let reply = self.default_bind_queue(session, vm);
                return Ok(self.reply(id, &reply));
            }
            _ => {
                panic!("this host receives only calls, shares and requests for default bind queues")
            }
        };
        let (session, nr) = (call.session, call.nr);
        let mut args = call.args.to_vec();
        let sent = Sent {
            session,
            args: args.clone(),
            segments: Segments::new(call.segments)
                .map(|segment| segment.unwrap().to_vec())
                .collect(),
            pages: Entries::new(call.pages)
                .map(|entry| entry.unwrap().collect())
                .collect(),
            wait,
        };
        let result = self.dispatch_call(session, nr, &mut args);
        self.sent.push(sent);
        self.reply.clear();
        let called = Called {
            result: result.map(|()| &[][..]),
            args: &args[..],
        };
        let point = if result.is_ok() && !self.pointless {
            self.fence_for(session, nr, &args)
        } else {
            None
        };
        let executed = Executed {
            called,
            fence: point,
            banned_queue: self.banned_queue.filter(|_| result.is_err()),
        };
        Reply::Called(executed).encode(id, &mut self.reply).unwrap();
        Ok(Reply::decode(&mut self.reply).unwrap().1)
    }

    fn wake(&mut self) {
        self.woken += 1;
    }
}

impl Host {
    fn dispatch_call(&mut self, session: SessionId, nr: u32, args: &mut [u8]) -> Result<(), Errno> {
        let failure = self
            .failure
            .filter(|_| self.failing.is_none_or(|failing| failing == nr));
        match (failure, nr) {
            (Some(errno), _) => Err(errno),
            (None, GEM_CREATE) => {
                let create = DrmXeGemCreate::mut_from_bytes(args).unwrap();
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
                let create = DrmXeVmCreate::mut_from_bytes(args).unwrap();
                create.vm_id = VM;
                let completion = if create.flags & DRM_XE_VM_CREATE_FLAG_LR_MODE == 0 {
                    Completion::Syncobj
                } else {
                    Completion::UserFence
                };
                let vm = HostVm {
                    completion,
                    bind_queue: None,
                };
                let replaced = self.vms.insert((session, VM), vm);
                assert!(replaced.is_none(), "this host gives a session one VM");
                Ok(())
            }
            (None, EXEC_QUEUE_CREATE) => {
                let create = DrmXeExecQueueCreate::mut_from_bytes(args).unwrap();
                create.exec_queue_id = QUEUE;
                Ok(())
            }
            (None, VM_DESTROY) => {
                let destroy = DrmXeVmDestroy::read_from_bytes(args).unwrap();
                let removed = self.vms.remove(&(session, destroy.vm_id));
                assert!(removed.is_some(), "the guest destroys a VM of its session");
                Ok(())
            }
            (None, EXEC_QUEUE_DESTROY) => {
                let id = DrmXeExecQueueDestroy::read_from_bytes(args)
                    .unwrap()
                    .exec_queue_id;
                if self.is_bind_queue(session, id) {
                    Err(Errno::ENOENT)
                } else {
                    Ok(())
                }
            }
            (None, VM_BIND) => {
                let bind = DrmXeVmBind::read_from_bytes(args).unwrap();
                match self.vms.get(&(session, bind.vm_id)) {
                    Some(HostVm {
                        completion: Completion::Syncobj,
                        bind_queue: None,
                    }) if bind.exec_queue_id == 0 => Err(Errno::EINVAL),
                    _ => Ok(()),
                }
            }
            (None, EXEC) => Ok(()),
            (None, GEM_MMAP_OFFSET) => panic!("the guest handles GEM_MMAP_OFFSET itself"),
            (None, nr) => panic!("no call {nr} reaches this host"),
        }
    }

    fn is_bind_queue(&self, session: SessionId, queue: u32) -> bool {
        self.vms.iter().any(|(&(of, _), vm)| {
            of == session && vm.bind_queue.is_some_and(|id| id.get() == queue)
        })
    }

    fn fence_for(&self, session: SessionId, nr: u32, args: &[u8]) -> Option<Fence> {
        match nr {
            EXEC => Some(Fence {
                queue: queue_id(QUEUE),
                point: NonZeroU64::new(POINT).unwrap(),
            }),
            VM_BIND => {
                let bind = DrmXeVmBind::read_from_bytes(args).unwrap();
                let vm = self.vms.get(&(session, bind.vm_id))?;
                if vm.completion != Completion::Syncobj {
                    return None;
                }
                let queue = match bind.exec_queue_id {
                    0 => vm.bind_queue?,
                    explicit => queue_id(explicit),
                };
                Some(Fence {
                    queue,
                    point: NonZeroU64::new(BIND_POINT).unwrap(),
                })
            }
            _ => None,
        }
    }

    fn default_bind_queue(&mut self, session: SessionId, vm: SessionVm) -> Reply<&'static [u8]> {
        let SessionVm::Created(VmId(vm)) = vm else {
            panic!("xe does not create a VM for each file");
        };
        match self.vms.get_mut(&(session, vm.get())) {
            None => Reply::Failed(Errno::ENOENT),
            Some(HostVm {
                completion: Completion::UserFence,
                ..
            }) => Reply::Failed(Errno::EINVAL),
            Some(HostVm {
                completion: Completion::Syncobj,
                bind_queue,
            }) => Reply::DefaultBindQueue {
                queue: *bind_queue.get_or_insert(queue_id(BIND_QUEUE)),
            },
        }
    }

    fn export(&mut self, object: SessionObject, share: ShareId) -> Reply<&'static [u8]> {
        if let Some(refused) = self.share_failure {
            return Reply::Failed(refused);
        }
        if self.shares.insert(share, object).is_some() {
            return Reply::Failed(Errno::EEXIST);
        }
        Reply::Done
    }

    fn import(&mut self, session: SessionId, share: ShareId) -> Reply<&'static [u8]> {
        if let Some(refused) = self.share_failure {
            return Reply::Failed(refused);
        }
        if !self.shares.contains_key(&share) {
            return Reply::Failed(Errno::ENOENT);
        }
        if !self.imported.insert((session, share)) {
            return Reply::Failed(Errno::EEXIST);
        }
        let object = ObjectId::new(FIRST_ID + self.objects).unwrap();
        self.objects += 1;
        Reply::Imported { object }
    }

    fn reply(&mut self, id: RequestId, reply: &Reply<&[u8]>) -> Reply<&mut [u8]> {
        self.reply.clear();
        reply.encode(id, &mut self.reply).unwrap();
        Reply::decode(&mut self.reply).unwrap().1
    }
}

/// The error number with which the host refuses every watch, which ends a wait at its first one.
pub(super) const WATCH_REFUSED: Errno = Errno::EBUSY;

impl Waits for Host {
    fn opened(&mut self) -> Result<Option<SessionId>, Errno> {
        Ok(Some(self.session.0))
    }

    fn woken(&mut self) -> u64 {
        0
    }

    fn sleep(&mut self, _: u64, _: u64) -> Slept {
        unreachable!("a wait ends at its first watch, which the host refuses")
    }

    fn ticks(&mut self, timeout: i64, _: bool) -> u64 {
        timeout.unsigned_abs()
    }

    fn mapped(&mut self, addr: u64) -> Option<(SessionObject, u64)> {
        let (start, object) = self.mapping.as_ref()?;
        let offset = addr.checked_sub(*start)?;
        let home = object.homes().home_for(Some(self.session.0), &self.lost)?;
        Some((home, offset))
    }

    fn watch(&mut self, target: Target) -> Result<WatchId, Errno> {
        self.watched.push(target);
        Err(WATCH_REFUSED)
    }

    fn state(&mut self, _: SessionId, _: WatchId) -> Option<WatchState> {
        unreachable!("the host starts no watch")
    }

    fn cancel(&mut self, _: SessionId, _: WatchId) {
        unreachable!("the host starts no watch")
    }
}
