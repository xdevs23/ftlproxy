// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_executor::TRANSFER_LEN;
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure, ObjectHandle, Part};
use ftlproxy_log::{Event, Log};
use ftlproxy_wire::{Errno, SessionId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Off {
    Unsupported,
    Failed(CopyFailure),
}

pub struct SessionLog {
    pub log: Arc<Log>,
    pub session: SessionId,
}

type OpenEngine = dyn FnOnce() -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> + Send;

pub struct Copier {
    open: Option<Box<OpenEngine>>,
    opened: Option<Result<Box<dyn CopyEngine>, Off>>,
    log: Option<SessionLog>,
}

impl Default for Copier {
    fn default() -> Copier {
        Copier {
            open: None,
            opened: Some(Err(Off::Unsupported)),
            log: None,
        }
    }
}

impl Copier {
    #[must_use]
    pub fn new(
        open: impl FnOnce() -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> + Send + 'static,
        log: Option<SessionLog>,
    ) -> Copier {
        Copier {
            open: Some(Box::new(open)),
            opened: None,
            log,
        }
    }

    pub fn takes(&mut self, object: &ObjectHandle) -> bool {
        self.opened().is_ok_and(|engine| engine.takes(object))
    }

    pub fn chunk_len(&mut self) -> u64 {
        self.opened()
            .map_or(TRANSFER_LEN as u64, |engine| engine.chunk_len())
    }

    /// # Errors
    ///
    /// Fails when the copier is off, or turns off because the copy failed, in which case the bytes
    /// of any part may have changed.
    pub fn read(&mut self, parts: &mut [Part<&mut [u8]>]) -> Result<(), Off> {
        let read = self.opened()?.read(parts);
        read.map_err(|failure| self.turn_off(Off::Failed(failure)))
    }

    /// # Errors
    ///
    /// Fails when the copier is off, or turns off because the copy failed, in which case any of
    /// the bytes may have got to their objects.
    pub fn write(&mut self, parts: &[Part<&[u8]>]) -> Result<(), Off> {
        let written = self.opened()?.write(parts);
        written.map_err(|failure| self.turn_off(Off::Failed(failure)))
    }

    fn opened(&mut self) -> Result<&mut Box<dyn CopyEngine>, Off> {
        let Copier { open, opened, log } = self;
        let opened = opened.get_or_insert_with(|| {
            let off = match open.take().map(|open| open()) {
                Some(Ok(Some(engine))) => return Ok(engine),
                Some(Err(failure)) => Off::Failed(failure),
                Some(Ok(None)) | None => Off::Unsupported,
            };
            Err(record(log.as_ref(), off))
        });
        opened.as_mut().map_err(|off| *off)
    }

    fn turn_off(&mut self, off: Off) -> Off {
        self.opened = Some(Err(record(self.log.as_ref(), off)));
        off
    }
}

fn record(log: Option<&SessionLog>, off: Off) -> Off {
    if let Some(SessionLog { log, session }) = log {
        let (step, errno) = match off {
            Off::Unsupported => (None, None),
            Off::Failed(CopyFailure { step, errno }) => (Some(step.to_owned()), errno),
        };
        log.write(Event::CopierOff {
            session: session.0,
            step,
            errno: errno.map(Errno::get),
        });
    }
    off
}
