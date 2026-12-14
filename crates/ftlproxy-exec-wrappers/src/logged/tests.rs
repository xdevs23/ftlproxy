// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ftlproxy_core::walk::{Completion, Ioctl, Registry, Visitor};
use ftlproxy_executor::{
    CallError, CallOutcome, DeferredBind, DisplayFiles, Events, Executor, Session, discard_events,
};
use ftlproxy_log::{Event, Log, LogFile};
use ftlproxy_wire::session::{Executed, ExportId, SessionReply, SessionRequest};
use ftlproxy_wire::{Called, DeviceIdentity, Errno, Health, SessionId};

use super::Logged;

#[derive(Clone, Copy)]
struct EmptyRegistry;

impl Registry for EmptyRegistry {
    fn ioctl<V: Visitor>(&self, _: u32) -> Option<Ioctl<V>> {
        None
    }

    fn file_vm(&self) -> Option<Completion> {
        None
    }
}

struct DeferredStubExecutor {
    outcomes: Arc<Mutex<VecDeque<Result<(), Errno>>>>,
}

impl DeferredStubExecutor {
    fn new(outcomes: impl IntoIterator<Item = Result<(), Errno>>) -> DeferredStubExecutor {
        DeferredStubExecutor {
            outcomes: Arc::new(Mutex::new(outcomes.into_iter().collect())),
        }
    }
}

impl Executor for DeferredStubExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn open(&self, _: Events) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(DeferredStubSession {
            outcomes: self.outcomes.clone(),
        }))
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        true
    }

    fn release_export(&self, _: ExportId) -> Result<(), Errno> {
        Ok(())
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        None
    }
}

struct DeferredStubSession {
    outcomes: Arc<Mutex<VecDeque<Result<(), Errno>>>>,
}

impl Session for DeferredStubSession {
    fn id(&self) -> SessionId {
        SessionId(7)
    }

    fn run(&mut self, _: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        unreachable!("test only exercises call_deferred")
    }

    fn call_deferred(&mut self, _: u32, args: &[u8], _: &[u8]) -> Result<CallOutcome, CallError> {
        let result = self.outcomes.lock().unwrap().pop_front().unwrap();
        Ok(CallOutcome {
            executed: Executed {
                called: Called {
                    result: Ok(Vec::new()),
                    args: args.to_vec(),
                },
                fence: None,
                banned_queue: None,
            },
            deferred_bind: Some(DeferredBind::new(move || result)),
        })
    }
}

fn logged_calls(path: &Path) -> Vec<(u32, u32, Option<u32>)> {
    Log::read(path)
        .unwrap()
        .into_iter()
        .filter_map(|record| match record.event {
            Event::Call {
                session, nr, errno, ..
            } => Some((session, nr, errno)),
            _ => None,
        })
        .collect()
}

#[test]
fn deferred_call_is_logged_only_after_wait_completes() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = LogFile::create(dir.path(), "test-logged-deferred").unwrap();
    let logged = Logged::new(
        DeferredStubExecutor::new([Ok(()), Err(Errno::EIO)]),
        log_file.log().clone(),
        EmptyRegistry,
    );
    let mut session = logged.open(discard_events()).unwrap();

    let first = session.call_deferred(0x40, &[], &[]).unwrap();
    let first_bind = first.deferred_bind.unwrap();
    assert_eq!(
        logged_calls(log_file.path()),
        [],
        "Event::Call must not be written before DeferredBind completes"
    );
    first_bind.wait().unwrap();
    assert_eq!(logged_calls(log_file.path()), [(7, 0x40, None)]);

    let second = session.call_deferred(0x41, &[], &[]).unwrap();
    let second_bind = second.deferred_bind.unwrap();
    assert_eq!(
        logged_calls(log_file.path()),
        [(7, 0x40, None)],
        "second Event::Call must not be written before its DeferredBind completes"
    );
    assert_eq!(second_bind.wait(), Err(Errno::EIO));
    assert_eq!(
        logged_calls(log_file.path()),
        [(7, 0x40, None), (7, 0x41, Some(Errno::EIO.get()))]
    );
}
