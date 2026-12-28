// SPDX-License-Identifier: GPL-3.0-only

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use ftlproxy_executor::{Executor, SessionGroup};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::ExportId;
use ftlproxy_wire::{ClientToken, Errno};
use rustix::rand::{GetRandomFlags, getrandom};

/// The clients of the host service whose control streams are open, by their tokens.
#[derive(Clone, Default)]
pub(crate) struct Clients(Arc<Mutex<HashMap<ClientToken, Arc<Client>>>>);

/// A client of the host service: the group of its sessions, and the exports that its sessions
/// made, which it alone may import and release, and which the host service releases once its
/// control stream ends.
pub(crate) struct Client {
    executor: Arc<dyn Executor>,
    group: SessionGroup,
    exports: Mutex<Exports>,
}

enum Exports {
    Held(HashSet<ExportId>),
    Ended,
}

/// A client that stays registered while its control stream is open.
pub(crate) struct Registered {
    clients: Clients,
    token: ClientToken,
    client: Arc<Client>,
}

impl Clients {
    /// Registers a client under a token that no one can guess, since any process that reaches the
    /// host service may present one.
    pub(crate) fn register(&self, executor: Arc<dyn Executor>) -> Result<Registered, Errno> {
        let client = Arc::new(Client {
            executor,
            group: SessionGroup::distinct(),
            exports: Mutex::new(Exports::Held(HashSet::new())),
        });
        loop {
            let token = random_token()?;
            let mut clients = lock(&self.0);
            if let Entry::Vacant(vacant) = clients.entry(token) {
                return Ok(Registered {
                    clients: self.clone(),
                    token,
                    client: vacant.insert(client).clone(),
                });
            }
        }
    }

    pub(crate) fn get(&self, token: ClientToken) -> Option<Arc<Client>> {
        lock(&self.0).get(&token).cloned()
    }
}

fn random_token() -> Result<ClientToken, Errno> {
    let mut bytes = [0; size_of::<u64>()];
    let filled = getrandom(&mut bytes, GetRandomFlags::empty()).map_err(|_| Errno::EIO)?;
    if filled != bytes.len() {
        return Err(Errno::EIO);
    }
    Ok(ClientToken(u64::from_ne_bytes(bytes)))
}

impl Registered {
    pub(crate) fn token(&self) -> ClientToken {
        self.token
    }

    pub(crate) fn client(&self) -> &Arc<Client> {
        &self.client
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        drop(lock(&self.clients.0).remove(&self.token));
        self.client.end();
    }
}

impl Client {
    pub(crate) fn group(&self) -> SessionGroup {
        self.group
    }

    /// Records an export that a session of the client made. Once the client ended, the export is
    /// released at once, and the recording fails with `ECANCELED`.
    pub(crate) fn hold(&self, export: ExportId) -> Result<(), Errno> {
        match &mut *lock(&self.exports) {
            Exports::Held(held) => {
                return if held.insert(export) {
                    Ok(())
                } else {
                    Err(Errno::EEXIST)
                };
            }
            Exports::Ended => {}
        }
        self.release_logged_by_the_executor(export);
        Err(Errno::ECANCELED)
    }

    pub(crate) fn holds(&self, export: ExportId) -> bool {
        match &*lock(&self.exports) {
            Exports::Held(held) => held.contains(&export),
            Exports::Ended => false,
        }
    }

    /// # Errors
    ///
    /// Fails with `ENOENT` for an export that the client does not hold, and with the error of the
    /// executor.
    pub(crate) fn release(&self, export: ExportId) -> Result<(), Errno> {
        let held = match &mut *lock(&self.exports) {
            Exports::Held(held) => held.remove(&export),
            Exports::Ended => false,
        };
        if !held {
            return Err(Errno::ENOENT);
        }
        self.executor.release_export(export)
    }

    fn end(&self) {
        let ended = std::mem::replace(&mut *lock(&self.exports), Exports::Ended);
        if let Exports::Held(held) = ended {
            for export in held {
                self.release_logged_by_the_executor(export);
            }
        }
    }

    fn release_logged_by_the_executor(&self, export: ExportId) {
        match self.executor.release_export(export) {
            Ok(()) | Err(_) => {}
        }
    }
}
