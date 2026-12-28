// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::io;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use ftlproxy_executor::{
    BindCall, CallError, CallOutcome, CancelFlag, DisplayFiles, Events, Executor, FileMapping,
    InProcess, InProcessExecutor, InProcessSession, MemoryBind, MemoryError, MemoryWatch,
    ObjectFile, ObjectFileError, Session, SessionGroup,
};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::{
    Executed, ExportId, ObjectId, SessionReply, SessionRequest, SessionVm, Watch,
};
use ftlproxy_wire::{DeviceIdentity, Errno, Health, SessionFile, SessionId};
use serde::{Deserialize, Serialize};
use serde_json::StreamDeserializer;
use serde_json::de::IoRead;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldMessage {
    Held { nr: u32, session: u32 },
    Run,
    Ran,
}

pub struct HoldStream {
    messages: StreamDeserializer<'static, IoRead<UnixStream>, HoldMessage>,
    stream: UnixStream,
}

impl HoldStream {
    /// # Errors
    ///
    /// Fails when the stream cannot be duplicated for reading.
    pub fn new(stream: UnixStream) -> io::Result<HoldStream> {
        let messages = serde_json::Deserializer::from_reader(stream.try_clone()?).into_iter();
        Ok(HoldStream { messages, stream })
    }

    /// # Errors
    ///
    /// Fails when writing to the stream fails.
    pub fn send(&mut self, message: HoldMessage) -> io::Result<()> {
        serde_json::to_writer(&mut self.stream, &message).map_err(io::Error::from)
    }

    /// # Errors
    ///
    /// Fails when reading from the stream fails, or when it contains text that is not a message.
    pub fn receive(&mut self) -> io::Result<Option<HoldMessage>> {
        self.messages.next().transpose().map_err(io::Error::from)
    }

    /// # Errors
    ///
    /// Fails when the stream is not connected.
    pub fn shutdown(&self) -> io::Result<()> {
        self.stream.shutdown(Shutdown::Both)
    }
}

pub struct Held<E> {
    inner: E,
    calls: Arc<[u32]>,
    peer: Arc<Mutex<HoldStream>>,
}

impl<E: Executor> Held<E> {
    /// # Errors
    ///
    /// Fails when `peer` cannot be duplicated for reading.
    pub fn new(inner: E, calls: &[u32], peer: UnixStream) -> io::Result<Held<E>> {
        Ok(Held {
            inner,
            calls: calls.into(),
            peer: Arc::new(Mutex::new(HoldStream::new(peer)?)),
        })
    }
}

impl<E: Executor> Executor for Held<E> {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        self.inner.identity()
    }

    fn open(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(HeldSession {
            inner: self.inner.open(group, events, file)?,
            calls: self.calls.clone(),
            peer: self.peer.clone(),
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

impl<E: InProcessExecutor> InProcessExecutor for Held<E> {
    fn open_in_process(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(HeldSession {
            inner: self.inner.open_in_process(group, events, file)?,
            calls: self.calls.clone(),
            peer: self.peer.clone(),
        }))
    }
}

struct HeldSession<S: Session + ?Sized> {
    inner: Box<S>,
    calls: Arc<[u32]>,
    peer: Arc<Mutex<HoldStream>>,
}

impl<S: Session + ?Sized> HeldSession<S> {
    fn held<T>(
        &mut self,
        nr: u32,
        operation: impl FnOnce(&mut S) -> Result<T, CallError>,
    ) -> Result<T, CallError> {
        if !self.calls.contains(&nr) {
            return operation(&mut self.inner);
        }
        let session = self.inner.id().0;
        let mut peer = lock(&self.peer);
        let failed = |_| CallError::Refused(Errno::EIO);
        peer.send(HoldMessage::Held { nr, session })
            .map_err(failed)?;
        if peer.receive().map_err(failed)? != Some(HoldMessage::Run) {
            return Err(CallError::Refused(Errno::EIO));
        }
        let reply = operation(&mut self.inner);
        peer.send(HoldMessage::Ran).map_err(failed)?;
        reply
    }
}

impl<S: InProcessSession + ?Sized> InProcess for HeldSession<S> {
    fn bind_memory(&mut self, bind: MemoryBind) -> Result<(), MemoryError> {
        self.inner.bind_memory(bind)
    }

    fn bind_call(&mut self, call: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        self.held(call.nr, |inner| inner.bind_call(call))
    }

    fn bind_call_deferred(&mut self, call: BindCall<'_>) -> Result<CallOutcome, CallError> {
        self.held(call.nr, |inner| inner.bind_call_deferred(call))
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

    fn file_mapping(&mut self, len: u64) -> Result<FileMapping, CallError> {
        self.inner.file_mapping(len)
    }
}

impl<S: Session + ?Sized> Session for HeldSession<S> {
    fn id(&self) -> SessionId {
        self.inner.id()
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        let SessionRequest::Call { nr, .. } = request else {
            return self.inner.run(request);
        };
        self.held(nr, |inner| inner.run(request))
    }

    fn call_deferred_bounded(
        &mut self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
        max_return_segments: u32,
    ) -> Result<CallOutcome, CallError> {
        if !self.calls.contains(&nr) {
            return self
                .inner
                .call_deferred_bounded(nr, args, segments, max_return_segments);
        }
        self.held(nr, |inner| {
            match inner.call_deferred_bounded(nr, args, segments, max_return_segments)? {
                CallOutcome::Concurrent(pending) => {
                    pending.run(&CancelFlag::new()).map(CallOutcome::Ready)
                }
                outcome => Ok(outcome),
            }
        })
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        self.inner.drain_binds()
    }
}
