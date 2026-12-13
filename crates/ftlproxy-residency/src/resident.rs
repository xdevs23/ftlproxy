// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::sync::Arc;

use ftlproxy_executor::{CallError, Session};
use ftlproxy_wire::Errno;
use ftlproxy_wire::pages::PageRun;
use ftlproxy_wire::session::ObjectId;
use vm_memory::GuestMemoryMmap;

use crate::pages::Runs;
use crate::written::{Changed, WriteBack};

pub trait Residency: Send + Sync {
    /// # Errors
    ///
    /// Fails with the error number of a residency that cannot store the object, such as `ENOMEM`.
    fn resident(&self, new: New, memory: &GuestMemoryMmap) -> Result<Box<dyn Resident>, Errno>;
}

pub enum New {
    GuestRam { size: u64, runs: Vec<PageRun> },
    Host { size: u64 },
}

pub trait Resident: Send {
    fn size(&self) -> u64;

    fn executor_form(&mut self) -> ExecutorForm<'_>;

    fn mappable(&mut self) -> Option<&mut dyn Mappable> {
        None
    }

    /// The resident of the same object in another session that imported it: both see the bytes
    /// that either one or the GPU writes, and keep one record of the bytes that they last
    /// exchanged with the executor.
    ///
    /// # Errors
    ///
    /// Fails with `ENOMEM` for a resident that the backend has no memory for.
    fn share(&self) -> Result<Box<dyn Resident>, Errno>;
}

impl dyn Resident {
    pub fn synced(&mut self) -> Option<&mut dyn Synced> {
        match self.executor_form() {
            ExecutorForm::Synced(synced) => Some(synced),
            ExecutorForm::Object | ExecutorForm::GuestPages(_) => None,
        }
    }
}

pub enum ExecutorForm<'a> {
    Synced(&'a mut dyn Synced),
    Object,
    GuestPages(&'a Runs),
}

pub trait Synced {
    /// # Errors
    ///
    /// Fails with the error number of a read or write that fails.
    fn write_back(
        &mut self,
        memory: &GuestMemoryMmap,
        id: ObjectId,
        write: &mut WriteBack,
    ) -> Result<(), CallError>;

    fn written(&mut self, at: usize, bytes: &[u8]);

    fn compared_len(&self) -> u64;

    /// # Errors
    ///
    /// Fails with the error number of guest RAM that cannot be written.
    fn apply(&mut self, memory: &GuestMemoryMmap, changed: Changed) -> Result<(), Errno>;
}

pub trait Mappable {
    /// # Errors
    ///
    /// Fails when the executor fails to give the bytes of the object.
    fn source(&mut self, session: &mut dyn Session, id: ObjectId) -> Result<Source, CallError>;
}

pub struct Source {
    pub file: Arc<File>,
    pub offset: u64,
    pub len: u64,
}
