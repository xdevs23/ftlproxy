// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::walk::{Completion, Ioctl, Registry, Visitor};
use ftlproxy_executor::{
    CallError, CallOutcome, CancelFlag, DeferredBind, DisplayFiles, Events, Executor, PendingCall,
    Session, SessionGroup, discard_events,
};
use ftlproxy_log::{Event, Log, LogFile};
use ftlproxy_wire::session::{Executed, ExportId, SessionReply, SessionRequest};
use ftlproxy_wire::{Called, DeviceIdentity, Errno, Health, SessionFile, SessionId};

use super::Logged;

#[derive(Clone, Copy)]
struct EmptyRegistry;

impl FileRegistry for EmptyRegistry {}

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

    fn open(&self, _: SessionGroup, _: Events, _: SessionFile) -> Result<Box<dyn Session>, Errno> {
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

    fn call_deferred_bounded(
        &mut self,
        _: u32,
        args: &[u8],
        _: &[u8],
        _: u32,
    ) -> Result<CallOutcome, CallError> {
        let result = self.outcomes.lock().unwrap().pop_front().unwrap();
        Ok(CallOutcome::DeferredBind {
            executed: Executed {
                called: Called {
                    result: Ok(Vec::new()),
                    args: args.to_vec(),
                },
                fence: None,
                banned_queue: None,
            },
            bind: DeferredBind::new(move || result),
        })
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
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
    let mut session = logged
        .open(
            SessionGroup::distinct(),
            discard_events(),
            SessionFile::Render,
        )
        .unwrap();

    let CallOutcome::DeferredBind {
        bind: first_bind, ..
    } = session.call_deferred(0x40, &[], &[]).unwrap()
    else {
        panic!("expected CallOutcome::DeferredBind");
    };
    assert_eq!(
        logged_calls(log_file.path()),
        [],
        "Event::Call must not be written before DeferredBind completes"
    );
    first_bind.wait().unwrap();
    assert_eq!(logged_calls(log_file.path()), [(7, 0x40, None)]);

    let CallOutcome::DeferredBind {
        bind: second_bind, ..
    } = session.call_deferred(0x41, &[], &[]).unwrap()
    else {
        panic!("expected CallOutcome::DeferredBind");
    };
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

enum ConcurrentStubOutcome {
    Executed(Result<(), Errno>),
    Refused(Errno),
}

struct ConcurrentStubExecutor {
    outcomes: Arc<Mutex<VecDeque<ConcurrentStubOutcome>>>,
}

impl ConcurrentStubExecutor {
    fn new(outcomes: impl IntoIterator<Item = ConcurrentStubOutcome>) -> ConcurrentStubExecutor {
        ConcurrentStubExecutor {
            outcomes: Arc::new(Mutex::new(outcomes.into_iter().collect())),
        }
    }
}

impl Executor for ConcurrentStubExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn open(&self, _: SessionGroup, _: Events, _: SessionFile) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(ConcurrentStubSession {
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

struct ConcurrentStubSession {
    outcomes: Arc<Mutex<VecDeque<ConcurrentStubOutcome>>>,
}

impl Session for ConcurrentStubSession {
    fn id(&self) -> SessionId {
        SessionId(9)
    }

    fn run(&mut self, _: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        unreachable!("test only exercises call_deferred")
    }

    fn call_deferred_bounded(
        &mut self,
        _: u32,
        args: &[u8],
        _: &[u8],
        _: u32,
    ) -> Result<CallOutcome, CallError> {
        let outcome = self.outcomes.lock().unwrap().pop_front().unwrap();
        let args = args.to_vec();
        Ok(CallOutcome::Concurrent(PendingCall::new(
            move |_| match outcome {
                ConcurrentStubOutcome::Executed(result) => Ok(Executed {
                    called: Called {
                        result: result.map(|()| Vec::new()),
                        args,
                    },
                    fence: None,
                    banned_queue: None,
                }),
                ConcurrentStubOutcome::Refused(errno) => Err(CallError::Refused(errno)),
            },
            None,
            None,
        )))
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

#[test]
fn concurrent_call_is_logged_only_after_run_completes() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = LogFile::create(dir.path(), "test-logged-concurrent").unwrap();
    let logged = Logged::new(
        ConcurrentStubExecutor::new([
            ConcurrentStubOutcome::Executed(Ok(())),
            ConcurrentStubOutcome::Executed(Err(Errno::ETIME)),
            ConcurrentStubOutcome::Refused(Errno::ECANCELED),
        ]),
        log_file.log().clone(),
        EmptyRegistry,
    );
    let mut session = logged
        .open(
            SessionGroup::distinct(),
            discard_events(),
            SessionFile::Render,
        )
        .unwrap();

    let CallOutcome::Concurrent(first) = session.call_deferred(0x50, &[], &[]).unwrap() else {
        panic!("expected CallOutcome::Concurrent");
    };
    assert_eq!(logged_calls(log_file.path()), []);
    assert!(first.run(&CancelFlag::new()).unwrap().called.result.is_ok());
    assert_eq!(logged_calls(log_file.path()), [(9, 0x50, None)]);

    let CallOutcome::Concurrent(second) = session.call_deferred(0x51, &[], &[]).unwrap() else {
        panic!("expected CallOutcome::Concurrent");
    };
    assert_eq!(logged_calls(log_file.path()), [(9, 0x50, None)]);
    assert_eq!(
        second.run(&CancelFlag::new()).unwrap().called.result,
        Err(Errno::ETIME)
    );
    assert_eq!(
        logged_calls(log_file.path()),
        [(9, 0x50, None), (9, 0x51, Some(Errno::ETIME.get()))]
    );

    let CallOutcome::Concurrent(third) = session.call_deferred(0x52, &[], &[]).unwrap() else {
        panic!("expected CallOutcome::Concurrent");
    };
    assert!(matches!(
        third.run(&CancelFlag::new()),
        Err(CallError::Refused(Errno::ECANCELED))
    ));
    let refused: Vec<_> = Log::read(log_file.path())
        .unwrap()
        .into_iter()
        .filter_map(|record| match record.event {
            Event::CallRefused {
                session, nr, errno, ..
            } => Some((session, nr, errno)),
            _ => None,
        })
        .collect();
    assert_eq!(refused, [(9, 0x52, Errno::ECANCELED.get())]);
}

#[test]
fn a_file_that_the_vendor_does_not_have_is_logged_as_refused() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = LogFile::create(dir.path(), "test-logged-refused-file").unwrap();
    let logged = Logged::new(
        DeferredStubExecutor::new([]),
        log_file.log().clone(),
        EmptyRegistry,
    );
    let opened = logged.open(
        SessionGroup::distinct(),
        discard_events(),
        SessionFile::Character(0),
    );
    assert_eq!(opened.err(), Some(Errno::ENODEV));
    let events: Vec<Event> = (Log::read(log_file.path()).unwrap().into_iter())
        .map(|record| record.event)
        .collect();
    assert_eq!(
        events,
        [Event::SessionRefused {
            errno: Errno::ENODEV.get()
        }]
    );
}

struct FileMappingStubExecutor {
    outcomes: Arc<Mutex<VecDeque<Result<bool, CallError>>>>,
}

impl Executor for FileMappingStubExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn open(&self, _: SessionGroup, _: Events, _: SessionFile) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(FileMappingStubSession {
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

impl ftlproxy_executor::InProcessExecutor for FileMappingStubExecutor {
    fn open_in_process(
        &self,
        _: SessionGroup,
        _: Events,
        _: SessionFile,
    ) -> Result<Box<dyn ftlproxy_executor::InProcessSession>, Errno> {
        Ok(Box::new(FileMappingStubSession {
            outcomes: self.outcomes.clone(),
        }))
    }
}

struct FileMappingStubSession {
    outcomes: Arc<Mutex<VecDeque<Result<bool, CallError>>>>,
}

impl Session for FileMappingStubSession {
    fn id(&self) -> SessionId {
        SessionId(11)
    }

    fn run(&mut self, _: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        unreachable!("test only exercises file_mapping")
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

impl ftlproxy_executor::InProcess for FileMappingStubSession {
    fn bind_memory(
        &mut self,
        _: ftlproxy_executor::MemoryBind,
    ) -> Result<(), ftlproxy_executor::MemoryError> {
        unreachable!()
    }

    fn bind_call(
        &mut self,
        _: ftlproxy_executor::BindCall<'_>,
    ) -> Result<Executed<Vec<u8>>, CallError> {
        unreachable!()
    }

    fn watch_memory(
        &mut self,
        _: ftlproxy_wire::session::Watch,
        _: ftlproxy_executor::MemoryWatch,
    ) -> Result<(), CallError> {
        unreachable!()
    }

    fn unbind(
        &mut self,
        _: ftlproxy_wire::session::SessionVm,
        _: u64,
        _: u64,
    ) -> Result<(), ftlproxy_executor::MemoryError> {
        unreachable!()
    }

    fn object_file(
        &mut self,
        _: ftlproxy_wire::session::ObjectId,
    ) -> Result<ftlproxy_executor::ObjectFile, ftlproxy_executor::ObjectFileError> {
        unreachable!()
    }

    fn file_mapping(&mut self, _: u64) -> Result<ftlproxy_executor::FileMapping, CallError> {
        let writable = self.outcomes.lock().unwrap().pop_front().unwrap()?;
        let file = Arc::new(tempfile::tempfile().unwrap());
        Ok(ftlproxy_executor::FileMapping { file, writable })
    }
}

#[test]
fn file_mapping_is_logged_with_writability_and_errors() {
    use ftlproxy_executor::InProcessExecutor;

    let dir = tempfile::tempdir().unwrap();
    let log_file = LogFile::create(dir.path(), "test-logged-file-mapping").unwrap();
    let refused = CallError::Refused(Errno::ENODEV);
    let logged = Logged::new(
        FileMappingStubExecutor {
            outcomes: Arc::new(Mutex::new(VecDeque::from([
                Ok(true),
                Ok(false),
                Err(refused.clone()),
            ]))),
        },
        log_file.log().clone(),
        EmptyRegistry,
    );
    let mut session = logged
        .open_in_process(
            SessionGroup::distinct(),
            discard_events(),
            SessionFile::Render,
        )
        .unwrap();

    assert!(session.file_mapping(4096).unwrap().writable);
    assert!(!session.file_mapping(8192).unwrap().writable);
    assert!(matches!(
        session.file_mapping(16384),
        Err(CallError::Refused(Errno::ENODEV))
    ));
    drop(session);

    let events: Vec<Event> = Log::read(log_file.path())
        .unwrap()
        .into_iter()
        .map(|record| record.event)
        .collect();
    assert_eq!(
        events,
        [
            Event::SessionOpened { session: 11 },
            Event::FileMapping {
                session: 11,
                len: 4096,
                writable: Some(true),
                error: None,
            },
            Event::FileMapping {
                session: 11,
                len: 8192,
                writable: Some(false),
                error: None,
            },
            Event::FileMapping {
                session: 11,
                len: 16384,
                writable: None,
                error: Some(refused.to_string()),
            },
            Event::SessionClosed { session: 11 },
        ]
    );
}
