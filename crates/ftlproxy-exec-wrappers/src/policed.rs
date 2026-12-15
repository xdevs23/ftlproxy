// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::host::HostVendor;
use ftlproxy_core::policy::HostRewrite;
use ftlproxy_executor::{
    BindCall, CallError, CallOutcome, DisplayFiles, Events, Executor, InProcess, InProcessExecutor,
    InProcessSession, MemoryBind, MemoryError, MemoryWatch, ObjectFile, ObjectFileError, Session,
};
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{
    Executed, ExportId, ObjectId, SessionReply, SessionRequest, SessionVm, Watch,
};
use ftlproxy_wire::{DeviceIdentity, Errno, Health, SessionId};

pub struct Policed<E, R> {
    inner: E,
    registry: R,
}

impl<E: Executor, R: HostVendor> Policed<E, R> {
    pub fn new(inner: E, registry: R) -> Policed<E, R> {
        Policed { inner, registry }
    }

    #[must_use]
    pub fn inner(&self) -> &E {
        &self.inner
    }

    #[must_use]
    pub fn vendor(&self) -> R {
        self.registry
    }
}

impl<E: Executor, R: HostVendor> Executor for Policed<E, R> {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        self.inner.identity()
    }

    fn open(&self, events: Events) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(PolicedSession {
            inner: self.inner.open(events)?,
            registry: self.registry,
        }))
    }

    fn health(&self) -> Health {
        self.inner.health()
    }

    fn replies(&self) -> bool {
        self.inner.replies()
    }

    fn runs_work(&self) -> bool {
        self.inner.runs_work()
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        self.inner.release_export(export)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        self.inner.display_files()
    }
}

impl<E: InProcessExecutor, R: HostVendor> InProcessExecutor for Policed<E, R> {
    fn open_in_process(&self, events: Events) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(PolicedSession {
            inner: self.inner.open_in_process(events)?,
            registry: self.registry,
        }))
    }
}

struct PolicedSession<S: ?Sized, R> {
    registry: R,
    inner: Box<S>,
}

impl<S: ?Sized, R: HostVendor> PolicedSession<S, R> {
    fn rewrite_for(&self, nr: u32, args: &[u8]) -> Option<HostRewrite> {
        self.registry
            .operation(nr, args)
            .and_then(|operation| self.registry.host_rewrite(operation))
    }

    fn apply_rewrite(
        &self,
        nr: u32,
        args: &[u8],
        executed: &mut Executed<Vec<u8>>,
    ) -> Result<(), CallError> {
        apply_host_rewrite(self.rewrite_for(nr, args), executed)
    }
}

fn apply_host_rewrite(
    rewrite: Option<HostRewrite>,
    executed: &mut Executed<Vec<u8>>,
) -> Result<(), CallError> {
    if let (Some(rewrite), Ok(returned)) = (rewrite, &mut executed.called.result)
        && let Some(data) = Segments::new(returned).next()
    {
        let data = data.map_err(|_| CallError::Refused(Errno::EIO))?;
        match rewrite {
            HostRewrite::Data(apply) => {
                apply(data).map_err(|_| CallError::Refused(Errno::EIO))?;
            }
            HostRewrite::Unsupported => executed.called.result = Err(Errno::ENODEV),
        }
    }
    Ok(())
}

impl<S: Session + ?Sized, R: HostVendor> Session for PolicedSession<S, R> {
    fn id(&self) -> SessionId {
        self.inner.id()
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        let SessionRequest::Call { nr, args, segments } = request else {
            return self.inner.run(request);
        };
        let mut executed = self.inner.call(nr, args, segments)?;
        self.apply_rewrite(nr, args, &mut executed)?;
        Ok(SessionReply::Executed(executed))
    }

    fn call_deferred(
        &mut self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
    ) -> Result<CallOutcome, CallError> {
        let rewrite = self.rewrite_for(nr, args);
        match self.inner.call_deferred(nr, args, segments)? {
            CallOutcome::Ready(mut executed) => {
                apply_host_rewrite(rewrite, &mut executed)?;
                Ok(CallOutcome::Ready(executed))
            }
            CallOutcome::DeferredBind { mut executed, bind } => {
                apply_host_rewrite(rewrite, &mut executed)?;
                Ok(CallOutcome::DeferredBind { executed, bind })
            }
            CallOutcome::Concurrent(pending) => Ok(CallOutcome::Concurrent(pending.map_executed(
                move |mut executed| {
                    apply_host_rewrite(rewrite, &mut executed)?;
                    Ok(executed)
                },
            ))),
        }
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        self.inner.drain_binds()
    }
}

impl<S: InProcessSession + ?Sized, R> InProcess for PolicedSession<S, R> {
    fn bind_memory(&mut self, bind: MemoryBind) -> Result<(), MemoryError> {
        self.inner.bind_memory(bind)
    }

    fn bind_call(&mut self, call: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        self.inner.bind_call(call)
    }

    fn bind_call_deferred(&mut self, call: BindCall<'_>) -> Result<CallOutcome, CallError> {
        self.inner.bind_call_deferred(call)
    }

    fn watch_memory(&mut self, watch: Watch, memory: MemoryWatch) -> Result<(), CallError> {
        self.inner.watch_memory(watch, memory)
    }

    fn unbind(&mut self, vm: SessionVm, addr: u64, len: u64) -> Result<(), MemoryError> {
        self.inner.unbind(vm, addr, len)
    }

    fn object_file(&mut self, object: ObjectId) -> Result<ObjectFile, ObjectFileError> {
        self.inner.object_file(object)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
    use ftlproxy_core::rewrite::Malformed;
    use ftlproxy_core::walk::{Completion, Feature, Ioctl, Operation, Registry, Visitor};
    use ftlproxy_executor::{
        CallError, CallOutcome, CancelFlag, DisplayFiles, Events, Executor, PendingCall, Session,
        discard_events,
    };
    use ftlproxy_wire::segment;
    use ftlproxy_wire::session::{Executed, ExportId, SessionReply, SessionRequest};
    use ftlproxy_wire::{Called, DeviceIdentity, Errno, Health, SessionId};

    use super::Policed;

    const NR_DATA: u32 = 0x60;
    const NR_UNSUPPORTED: u32 = 0x61;

    #[derive(Clone, Copy)]
    struct TestVendor;

    impl Registry for TestVendor {
        fn ioctl<V: Visitor>(&self, _: u32) -> Option<Ioctl<V>> {
            None
        }

        fn file_vm(&self) -> Option<Completion> {
            None
        }

        fn operation(&self, nr: u32, _: &[u8]) -> Option<Operation> {
            Some(Operation { nr, selector: None })
        }
    }

    fn flip_first_byte(bytes: &mut [u8]) -> Result<(), Malformed> {
        let first = bytes.first_mut().ok_or(Malformed)?;
        *first ^= 0xff;
        Ok(())
    }

    impl Policy for TestVendor {
        fn check_use(&self, _: &dyn Feature) -> Result<(), UseDenied> {
            Ok(())
        }

        fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
            match operation.nr {
                NR_DATA => Some(HostRewrite::Data(flip_first_byte)),
                NR_UNSUPPORTED => Some(HostRewrite::Unsupported),
                _ => None,
            }
        }
    }

    struct ConcurrentExecutor {
        interrupted: Arc<AtomicBool>,
    }

    impl Executor for ConcurrentExecutor {
        fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
            Err(Errno::EOPNOTSUPP)
        }

        fn open(&self, _: Events) -> Result<Box<dyn Session>, Errno> {
            Ok(Box::new(ConcurrentSession {
                interrupted: self.interrupted.clone(),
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

    struct ConcurrentSession {
        interrupted: Arc<AtomicBool>,
    }

    impl Session for ConcurrentSession {
        fn id(&self) -> SessionId {
            SessionId(3)
        }

        fn run(&mut self, _: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
            unreachable!("test only exercises call_deferred")
        }

        fn call_deferred(
            &mut self,
            _: u32,
            args: &[u8],
            _: &[u8],
        ) -> Result<CallOutcome, CallError> {
            let args = args.to_vec();
            let interrupted = self.interrupted.clone();
            Ok(CallOutcome::Concurrent(PendingCall::new(
                move |_| {
                    let mut segments = Vec::new();
                    segment::append(&mut segments, &[0xaa, 0x11]).unwrap();
                    Ok(Executed {
                        called: Called {
                            result: Ok(segments),
                            args,
                        },
                        fence: None,
                        banned_queue: None,
                        bind_queue: None,
                    })
                },
                Some(Arc::new(move |_| {
                    interrupted.store(true, Ordering::Release);
                    Ok(())
                })),
                None,
            )))
        }

        fn drain_binds(&mut self) -> Result<(), CallError> {
            Ok(())
        }
    }

    #[test]
    fn policed_session_applies_host_rewrite_on_concurrent_call() {
        let interrupted = Arc::new(AtomicBool::new(false));
        let policed = Policed::new(
            ConcurrentExecutor {
                interrupted: interrupted.clone(),
            },
            TestVendor,
        );
        let mut session = policed.open(discard_events()).unwrap();

        let CallOutcome::Concurrent(data_call) = session.call_deferred(NR_DATA, &[], &[]).unwrap()
        else {
            panic!("expected CallOutcome::Concurrent");
        };
        data_call.interrupter().unwrap()(1).unwrap();
        assert!(interrupted.load(Ordering::Acquire));
        let executed = data_call.run(&CancelFlag::new()).unwrap();
        let mut returned = executed.called.result.unwrap();
        let bytes = ftlproxy_wire::segment::Segments::new(&mut returned)
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(bytes, &[0x55, 0x11]);

        let CallOutcome::Concurrent(unsupported) =
            session.call_deferred(NR_UNSUPPORTED, &[], &[]).unwrap()
        else {
            panic!("expected CallOutcome::Concurrent");
        };
        let executed = unsupported.run(&CancelFlag::new()).unwrap();
        assert_eq!(executed.called.result, Err(Errno::ENODEV));
    }
}
