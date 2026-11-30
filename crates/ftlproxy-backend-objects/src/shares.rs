// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem;
use std::sync::{Arc, Mutex};

use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Resident;
use ftlproxy_wire::session::ExportId;
use ftlproxy_wire::{Errno, ShareId};

/// Releases an export of the executor once no share holds it.
pub type ReleaseExport = Arc<dyn Fn(ExportId) + Send + Sync>;

/// The shares of one generation of the device: each holds the export of its object on the
/// executor, if its bytes live there, and the resident from which an import gets its own. Once
/// closed, the table releases every share it had and refuses new ones, so that nothing of a
/// generation outlives it.
pub struct Shares {
    release: ReleaseExport,
    table: Mutex<Table>,
}

enum Table {
    Open(HashMap<ShareId, Share>),
    Closed,
}

pub(crate) struct Share {
    pub(crate) export: Option<ExportId>,
    pub(crate) template: Box<dyn Resident>,
}

pub(crate) struct Imported {
    pub(crate) export: Option<ExportId>,
    pub(crate) resident: Box<dyn Resident>,
}

impl Shares {
    #[must_use]
    pub fn new(release: ReleaseExport) -> Shares {
        Shares {
            release,
            table: Mutex::new(Table::Open(HashMap::new())),
        }
    }

    /// Adds a share, or releases its export when the share cannot be added.
    pub(crate) fn insert(&self, id: ShareId, share: Share) -> Result<(), Errno> {
        let errno = match &mut *lock(&self.table) {
            Table::Open(shares) => match shares.entry(id) {
                Entry::Vacant(vacant) => {
                    let _added = vacant.insert(share);
                    return Ok(());
                }
                Entry::Occupied(_) => Errno::EEXIST,
            },
            Table::Closed => Errno::ECANCELED,
        };
        self.release_export_of(&share);
        Err(errno)
    }

    pub(crate) fn import(&self, id: ShareId) -> Result<Imported, Errno> {
        match &*lock(&self.table) {
            Table::Open(shares) => {
                let share = shares.get(&id).ok_or(Errno::ENOENT)?;
                Ok(Imported {
                    export: share.export,
                    resident: share.template.share()?,
                })
            }
            Table::Closed => Err(Errno::ENOENT),
        }
    }

    /// Ends the share `id`: the objects that sessions imported from it remain.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for a share that the table lacks.
    pub fn release(&self, id: ShareId) -> Result<(), Errno> {
        let share = match &mut *lock(&self.table) {
            Table::Open(shares) => shares.remove(&id),
            Table::Closed => None,
        };
        self.release_export_of(&share.ok_or(Errno::ENOENT)?);
        Ok(())
    }

    /// Releases every share, and refuses the shares that come after.
    pub fn close(&self) {
        let closed = mem::replace(&mut *lock(&self.table), Table::Closed);
        if let Table::Open(shares) = closed {
            for share in shares.values() {
                self.release_export_of(share);
            }
        }
    }

    fn release_export_of(&self, share: &Share) {
        if let Some(export) = share.export {
            (self.release)(export);
        }
    }
}

impl Drop for Shares {
    fn drop(&mut self) {
        self.close();
    }
}
