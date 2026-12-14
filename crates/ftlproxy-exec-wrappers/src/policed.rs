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
    fn apply_rewrite(
        &self,
        nr: u32,
        args: &[u8],
        executed: &mut Executed<Vec<u8>>,
    ) -> Result<(), CallError> {
        let rewrite = self
            .registry
            .operation(nr, args)
            .and_then(|operation| self.registry.host_rewrite(operation));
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
        let mut outcome = self.inner.call_deferred(nr, args, segments)?;
        self.apply_rewrite(nr, args, &mut outcome.executed)?;
        Ok(outcome)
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
