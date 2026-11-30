// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::sync::{Arc, Mutex};

use ftlproxy_exec_objects::Table;
use ftlproxy_host_driver::Mapped;
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ExportId;

/// The exports of the sessions of one emulated executor: the bytes of each exported object, which
/// the sessions that import it share with the session that exported it.
#[derive(Default)]
pub(crate) struct Exports(Mutex<Table<Export>>);

#[derive(Clone)]
pub(crate) struct Export {
    pub(crate) buffer: u32,
    pub(crate) size: u64,
    pub(crate) mapping: Arc<dyn Mapped>,
    pub(crate) file: Arc<File>,
}

impl Exports {
    pub(crate) fn insert(&self, export: Export) -> Result<ExportId, Errno> {
        Ok(ExportId(lock(&self.0).insert(export)?.get()))
    }

    pub(crate) fn get(&self, export: ExportId) -> Result<Export, Errno> {
        lock(&self.0).get(export.0).cloned()
    }

    pub(crate) fn release(&self, export: ExportId) -> Result<(), Errno> {
        lock(&self.0)
            .remove(export.0)
            .map(drop)
            .ok_or(Errno::ENOENT)
    }
}
