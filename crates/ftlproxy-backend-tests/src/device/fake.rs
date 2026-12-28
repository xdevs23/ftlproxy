// SPDX-License-Identifier: GPL-3.0-only

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use ftlproxy_executor::{CallError, DisplayFiles, Events, Executor, Session, SessionGroup};
use ftlproxy_uapi_xe::DrmXeGemCreate;
use ftlproxy_wire::session::{
    Executed, ExportId, Fence, ObjectId, QueueId, SessionEvent, SessionReply, SessionRequest,
    SessionVm,
};
use zerocopy::FromBytes;

use ftlproxy_backend_test_support::identity;
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{Called, DeviceIdentity, Errno, Health, SessionFile, SessionId};
use ftlproxy_xe::nr::GEM_CREATE;

pub(super) const ECHO: u32 = 1;
pub(super) const LOSE: u32 = 2;
pub(super) const BLOCK: u32 = 3;
pub(super) const PANIC: u32 = 4;
pub(super) const SIGNAL: u32 = 5;
pub(super) const LOSE_LATER: u32 = 6;

pub(super) const FILE_VM_BIND_QUEUE: QueueId = QueueId::new(7).unwrap();

pub(super) struct FakeExecutor {
    gate: Arc<Gate>,
    exports: Arc<Exports>,
    files_writable: bool,
    files_map_once: bool,
}

struct Gate {
    entered: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
}

/// The exports of the executor, which an export passes through the gate to make.
struct Exports {
    made: Mutex<u32>,
    ledger: Mutex<Sender<Ledgered>>,
}

/// What happened to the exports and sessions of the executor, in the order in which it happened.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ledgered {
    Exported(ObjectId, ExportId),
    Imported(ExportId, ObjectId),
    Released(ExportId),
    SessionEnded,
}

pub(super) struct GateControl {
    pub(super) entered: Receiver<()>,
    pub(super) release: Sender<()>,
    pub(super) ledger: Receiver<Ledgered>,
}

impl GateControl {
    /// Lets one call or export through the gate once it waits there.
    pub(super) fn open_once(&self) {
        self.entered.recv().unwrap();
        self.release.send(()).unwrap();
    }

    /// What the executor ledgered since the last look, without waiting.
    pub(super) fn ledgered(&self) -> Vec<Ledgered> {
        self.ledger.try_iter().collect()
    }

    /// What the executor ledgered up to the end of a session, waiting for that end.
    pub(super) fn ledgered_until_a_session_ends(&self) -> Vec<Ledgered> {
        let mut ledgered = Vec::new();
        for entry in &self.ledger {
            let ended = entry == Ledgered::SessionEnded;
            ledgered.push(entry);
            if ended {
                break;
            }
        }
        ledgered
    }
}

pub(super) fn gated_executor() -> (FakeExecutor, GateControl) {
    let (entered, entered_receiver) = mpsc::channel();
    let (release_sender, release) = mpsc::channel();
    let (ledger, ledger_receiver) = mpsc::channel();
    let gate = Gate {
        entered: Mutex::new(entered),
        release: Mutex::new(release),
    };
    let exports = Exports {
        made: Mutex::new(0),
        ledger: Mutex::new(ledger),
    };
    let control = GateControl {
        entered: entered_receiver,
        release: release_sender,
        ledger: ledger_receiver,
    };
    let executor = FakeExecutor {
        gate: Arc::new(gate),
        exports: Arc::new(exports),
        files_writable: true,
        files_map_once: false,
    };
    (executor, control)
}

impl FakeExecutor {
    /// The executor, whose sessions have host files that the host kernel maps read-only.
    pub(super) fn with_read_only_files(self) -> FakeExecutor {
        FakeExecutor {
            files_writable: false,
            ..self
        }
    }

    /// The executor, whose sessions have host files that the host kernel maps only once.
    pub(super) fn with_files_that_map_once(self) -> FakeExecutor {
        FakeExecutor {
            files_map_once: true,
            ..self
        }
    }

    pub(super) fn session(&self, events: Events) -> FakeSession {
        FakeSession {
            gate: self.gate.clone(),
            exports: self.exports.clone(),
            created: 0,
            events,
            files_writable: self.files_writable,
            files_map_once: self.files_map_once,
            file_mapped: false,
        }
    }
}

impl Gate {
    fn pass(&self) {
        lock(&self.entered).send(()).unwrap();
        lock(&self.release).recv().unwrap();
    }
}

impl Exports {
    fn ledger(&self, ledgered: Ledgered) {
        let _unread_once_the_test_ended = lock(&self.ledger).send(ledgered);
    }

    fn export(&self, object: ObjectId) -> ExportId {
        let export = {
            let mut made = lock(&self.made);
            *made += 1;
            ExportId(*made)
        };
        self.ledger(Ledgered::Exported(object, export));
        export
    }
}

impl Executor for FakeExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(identity())
    }

    fn open(
        &self,
        _: SessionGroup,
        events: Events,
        _: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(self.session(events)))
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        true
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        self.exports.ledger(Ledgered::Released(export));
        Ok(())
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        None
    }
}

pub(super) struct FakeSession {
    gate: Arc<Gate>,
    exports: Arc<Exports>,
    created: u32,
    events: Events,
    pub(super) files_writable: bool,
    files_map_once: bool,
    file_mapped: bool,
}

impl FakeSession {
    /// Whether the host kernel refuses a mapping of the host file, as it does for a file that maps
    /// only once and has mapped already.
    pub(super) fn refuses_file_mapping(&mut self) -> bool {
        let mapped_before = std::mem::replace(&mut self.file_mapped, true);
        self.files_map_once && mapped_before
    }

    fn create(&mut self) -> u32 {
        self.created += 1;
        self.created
    }
}

impl Drop for FakeSession {
    fn drop(&mut self) {
        self.exports.ledger(Ledgered::SessionEnded);
    }
}

impl Session for FakeSession {
    fn id(&self) -> SessionId {
        SessionId(1)
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        let (nr, args, segments) = match request {
            SessionRequest::Call {
                nr, args, segments, ..
            } => (nr, args, segments),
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
            SessionRequest::Export(object) => {
                let export = self.exports.export(object);
                self.gate.pass();
                return Ok(SessionReply::Exported(export));
            }
            SessionRequest::Import(export) => {
                let object = ObjectId::new(self.create()).unwrap();
                self.exports.ledger(Ledgered::Imported(export, object));
                return Ok(SessionReply::Imported(object));
            }
            SessionRequest::DefaultBindQueue(SessionVm::OfFile) => {
                return Ok(SessionReply::DefaultBindQueue(FILE_VM_BIND_QUEUE));
            }
            SessionRequest::DefaultBindQueue(SessionVm::Created(_)) => {
                return Err(CallError::Refused(Errno::ENOENT));
            }
            _ => unreachable!("the backend runs no other requests here"),
        };
        let mut args = args.to_vec();
        match nr {
            LOSE => return Err(CallError::Lost),
            SIGNAL => (self.events)(SessionEvent::FenceSignalled(point_2())),
            LOSE_LATER => (self.events)(SessionEvent::Lost(Errno::EIO)),
            PANIC => panic!("the executor breaks"),
            BLOCK => self.gate.pass(),
            GEM_CREATE => {
                DrmXeGemCreate::mut_from_bytes(&mut args).unwrap().handle = self.create();
            }
            _ => {}
        }
        Ok(SessionReply::Executed(Executed {
            called: Called {
                result: Ok(segments.to_vec()),
                args,
            },
            fence: None,
            banned_queue: None,
        }))
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

pub(super) fn point_2() -> Fence {
    Fence {
        queue: QueueId(NonZeroU32::MIN),
        point: NonZeroU64::new(2).unwrap(),
    }
}
