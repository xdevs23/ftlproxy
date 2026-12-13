// SPDX-License-Identifier: GPL-3.0-only

use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex};

use ftlproxy_exec_objects::Table;
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ExportId;

/// The exports of the sessions of one executor: the dma-buf of each, which holds its host object
/// until the export is released.
#[derive(Default)]
pub struct Exports(Mutex<Table<Export>>);

#[derive(Clone)]
pub(crate) struct Export {
    pub(crate) buffer: Arc<OwnedFd>,
    pub(crate) size: u64,
}

impl Exports {
    pub(crate) fn insert(&self, buffer: OwnedFd, size: u64) -> Result<ExportId, Errno> {
        let export = Export {
            buffer: Arc::new(buffer),
            size,
        };
        Ok(ExportId(lock(&self.0).insert(export)?.get()))
    }

    pub(crate) fn get(&self, export: ExportId) -> Result<Export, Errno> {
        lock(&self.0).get(export.0).cloned()
    }

    /// Duplicates the dma-buf file descriptor for `export`.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for an export that the table lacks, or with the OS error if duplicating
    /// the descriptor fails.
    pub fn clone_fd(&self, export: ExportId) -> Result<OwnedFd, Errno> {
        let buffer = self.get(export)?.buffer;
        buffer
            .as_fd()
            .try_clone_to_owned()
            .map_err(|error| ftlproxy_executor::errno(&error))
    }

    /// Releases the export: sessions can no longer import it, and the dma-buf closes once no
    /// import that runs holds it.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for an export that the table lacks.
    pub fn release(&self, export: ExportId) -> Result<(), Errno> {
        lock(&self.0)
            .remove(export.0)
            .map(drop)
            .ok_or(Errno::ENOENT)
    }
}
