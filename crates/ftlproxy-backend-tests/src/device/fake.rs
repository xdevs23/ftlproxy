// SPDX-License-Identifier: GPL-3.0-only

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use ftlproxy_executor::{CallError, Events, Executor, Session};
use ftlproxy_uapi_xe::DrmXeGemCreate;
use ftlproxy_wire::session::{
    Executed, Fence, QueueId, SessionEvent, SessionReply, SessionRequest,
};
use zerocopy::FromBytes;

use ftlproxy_backend::testing::identity;
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{Called, DeviceIdentity, Errno, Health, SessionId};
use ftlproxy_xe::testing::GEM_CREATE;

pub(super) const ECHO: u32 = 1;
pub(super) const LOSE: u32 = 2;
pub(super) const BLOCK: u32 = 3;
pub(super) const PANIC: u32 = 4;
pub(super) const SIGNAL: u32 = 5;
pub(super) const LOSE_LATER: u32 = 6;

pub(super) struct FakeExecutor(pub(super) Arc<Gate>);

pub(super) struct Gate {
    entered: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
}

pub(super) struct GateControl {
    pub(super) entered: Receiver<()>,
    pub(super) release: Sender<()>,
}

pub(super) fn gated_executor() -> (FakeExecutor, GateControl) {
    let (entered, entered_receiver) = mpsc::channel();
    let (release_sender, release) = mpsc::channel();
    let gate = Gate {
        entered: Mutex::new(entered),
        release: Mutex::new(release),
    };
    let control = GateControl {
        entered: entered_receiver,
        release: release_sender,
    };
    (FakeExecutor(Arc::new(gate)), control)
}

impl Executor for FakeExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(identity())
    }

    fn open(&self, events: Events) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(FakeSession::new(&self.0, events)))
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        true
    }
}

pub(super) struct FakeSession {
    gate: Arc<Gate>,
    created: u32,
    events: Events,
}

impl FakeSession {
    pub(super) fn new(gate: &Arc<Gate>, events: Events) -> FakeSession {
        FakeSession {
            gate: gate.clone(),
            created: 0,
            events,
        }
    }
}

impl Session for FakeSession {
    fn id(&self) -> SessionId {
        SessionId(1)
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        let (nr, args, segments) = match request {
            SessionRequest::Call { nr, args, segments } => (nr, args, segments),
            SessionRequest::Read(range) => {
                return Ok(SessionReply::Bytes(vec![0; range.len as usize]));
            }
            SessionRequest::Watch(watch) => {
                let fired = SessionEvent::WatchFired {
                    watch: watch.watch,
                    result: Err(Errno::EIO),
                };
                (self.events)(fired);
                return Ok(SessionReply::Done);
            }
            _ => unreachable!("the backend runs no other requests here"),
        };
        let mut args = args.to_vec();
        match nr {
            LOSE => return Err(CallError::Lost),
            SIGNAL => (self.events)(SessionEvent::FenceSignalled(point_2())),
            LOSE_LATER => (self.events)(SessionEvent::Lost(Errno::EIO)),
            PANIC => panic!("the executor breaks"),
            BLOCK => {
                lock(&self.gate.entered).send(()).unwrap();
                lock(&self.gate.release).recv().unwrap();
            }
            GEM_CREATE => {
                self.created += 1;
                DrmXeGemCreate::mut_from_bytes(&mut args).unwrap().handle = self.created;
            }
            _ => {}
        }
        Ok(SessionReply::Executed(Executed {
            called: Called {
                result: Ok(segments.to_vec()),
                args,
            },
            fence: None,
        }))
    }
}

pub(super) fn point_2() -> Fence {
    Fence {
        queue: QueueId(NonZeroU32::MIN),
        point: NonZeroU64::new(2).unwrap(),
    }
}
