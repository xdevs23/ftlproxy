// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::File;
use std::sync::{Arc, Mutex, Weak};

use ftlproxy_executor::SessionGroup;
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{Errno, SessionId};

/// The host files of the open sessions of one executor on character devices of the vendor, by the
/// group of each session, for the calls of one session that name the file of another.
#[derive(Debug, Default)]
pub struct CharacterFiles(Mutex<HashMap<(SessionGroup, SessionId), Weak<File>>>);

/// The character files of the sessions of one group.
#[derive(Clone, Debug)]
pub struct GroupFiles {
    files: Arc<CharacterFiles>,
    group: SessionGroup,
}

impl CharacterFiles {
    #[must_use]
    pub fn of_group(self: &Arc<Self>, group: SessionGroup) -> GroupFiles {
        GroupFiles {
            files: self.clone(),
            group,
        }
    }
}

impl Default for GroupFiles {
    /// The files of a group of its own.
    fn default() -> GroupFiles {
        Arc::<CharacterFiles>::default().of_group(SessionGroup::distinct())
    }
}

impl GroupFiles {
    /// Lists `file` as the host file of `session` until the listing goes.
    ///
    /// # Errors
    ///
    /// Fails with `EEXIST` for a session that the group lists already.
    pub(crate) fn list(&self, session: SessionId, file: Arc<File>) -> Result<ListedFile, Errno> {
        let mut files = lock(&self.files.0);
        let key = (self.group, session);
        let Entry::Vacant(slot) = files.entry(key) else {
            return Err(Errno::EEXIST);
        };
        let inserted = slot.insert(Arc::downgrade(&file));
        debug_assert_eq!(inserted.as_ptr(), Arc::as_ptr(&file));
        Ok(ListedFile {
            files: self.files.clone(),
            key,
            file,
        })
    }

    /// The host file of the open session `session` of the group, if it is a file of a character
    /// device.
    pub(crate) fn get(&self, session: SessionId) -> Option<Arc<File>> {
        lock(&self.files.0)
            .get(&(self.group, session))
            .and_then(Weak::upgrade)
    }
}

/// The host file of an open session, which its executor lists while the session holds it if it is
/// the file of a character device.
#[derive(Debug)]
pub(crate) enum HostFile {
    Render(Arc<File>),
    Character(ListedFile),
}

impl HostFile {
    pub(crate) fn file(&self) -> &Arc<File> {
        match self {
            HostFile::Render(file) | HostFile::Character(ListedFile { file, .. }) => file,
        }
    }
}

/// The host file of an open session on the list of the character files of its executor.
#[derive(Debug)]
pub(crate) struct ListedFile {
    files: Arc<CharacterFiles>,
    key: (SessionGroup, SessionId),
    file: Arc<File>,
}

impl Drop for ListedFile {
    fn drop(&mut self) {
        let removed = lock(&self.files.0).remove(&self.key);
        debug_assert_eq!(
            removed.as_ref().map(Weak::as_ptr),
            Some(Arc::as_ptr(&self.file)),
            "listed character file was removed while its handle remained alive"
        );
    }
}

#[cfg(test)]
mod tests;
